use anyhow::Context;
use tracing::info;
use wm_common::{
  try_warn, SpawnTarget, WindowRuleEvent, WindowState, WmEvent,
};
use wm_platform::{NativeWindow, Point, RectDelta};

use crate::{
  commands::{
    container::{
      attach_container, set_focused_descendant, tiling_insertion_target,
    },
    window::run_window_rules,
  },
  models::{
    Container, Monitor, NativeWindowProperties, NonTilingWindow,
    TilingWindow, WindowContainer, Workspace,
  },
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn manage_window(
  native_window: NativeWindow,
  target_parent: Option<Container>,
  state: &mut WmState,
  config: &mut UserConfig,
) -> anyhow::Result<()> {
  let Some(native_properties) =
    check_is_manageable(&native_window).unwrap_or(None)
  else {
    return Ok(());
  };

  let cursor_position = match config.value.window_behavior.spawn_on {
    SpawnTarget::Cursor => state.dispatcher.cursor_position().ok(),
    _ => None,
  };

  insert_window(
    native_window,
    native_properties,
    target_parent,
    cursor_position.as_ref(),
    state,
    config,
  )
}

/// Adds a manageable window to the container tree and gives it focus.
///
/// `cursor_position` is only used with `SpawnTarget::Cursor`.
fn insert_window(
  native_window: NativeWindow,
  native_properties: NativeWindowProperties,
  target_parent: Option<Container>,
  cursor_position: Option<&Point>,
  state: &mut WmState,
  config: &mut UserConfig,
) -> anyhow::Result<()> {
  // Create the window instance. This may fail if the window handle has
  // already been destroyed.
  let window = try_warn!(create_window(
    native_window,
    native_properties,
    target_parent,
    cursor_position,
    state,
    config
  ));

  // Set the newly added window as focus descendant. This means the window
  // rules will be run as if the window is focused.
  set_focused_descendant(&window.clone().into(), None);

  // Window might be detached if `ignore` command has been invoked.
  let updated_window = run_window_rules(
    window.clone(),
    &WindowRuleEvent::Manage,
    state,
    config,
  )?;

  if let Some(window) = updated_window {
    info!("New window managed: {window}");

    state.emit_event(WmEvent::WindowManaged {
      managed_window: window.to_dto()?,
    });

    // OS focus should be set to the newly added window in case it's not
    // already focused.
    state.pending_sync.queue_focus_change();

    // Normally, a `PlatformEvent::WindowFocused` event is what triggers
    // focus effects and workspace reordering to be applied. However, when
    // a window is first launched, this event can come before the
    // window is managed, and so we need to force an update here.
    state.pending_sync.queue_focused_effect_update();
    state.pending_sync.queue_workspace_to_reorder(
      window.workspace().context("No workspace.")?,
    );

    // Sibling containers need to be redrawn if the window is tiling.
    state.pending_sync.queue_container_to_redraw(
      if window.state() == WindowState::Tiling {
        window.parent().context("No parent.")?
      } else {
        window.into()
      },
    );
  }

  Ok(())
}

/// Checks if a window is manageable and retrieves its native properties.
///
/// Returns `Ok(Some(properties))` if the window is manageable and its
/// properties were retrieved successfully.
fn check_is_manageable(
  native_window: &NativeWindow,
) -> anyhow::Result<Option<NativeWindowProperties>> {
  if !native_window.is_visible()? {
    return Ok(None);
  }

  #[cfg(target_os = "macos")]
  {
    use wm_platform::NativeWindowExtMacOs;

    let is_standard_window = native_window.role()? == "AXWindow"
      && native_window.subrole()? == "AXStandardWindow";

    if !is_standard_window {
      return Ok(None);
    }
  }

  // Ensure window has a valid process name, title, etc.
  let native_properties = NativeWindowProperties::try_from(native_window)?;

  #[cfg(target_os = "windows")]
  {
    use wm_platform::{
      NativeWindowWindowsExt, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE,
      WS_EX_TOOLWINDOW,
    };

    // TODO: Temporary fix for managing Flow Launcher until a force manage
    // command is added.
    let is_flow_launcher = native_properties.process_name
      == "Flow.Launcher"
      && native_properties.title == "Flow.Launcher";

    if !is_flow_launcher {
      // Ensure window is top-level (i.e. not a child window). Ignore
      // windows that cannot be focused or if they're unavailable in
      // task switcher (alt+tab menu).
      if native_window.has_window_style(WS_CHILD)
        || native_window
          .has_window_style_ex(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW)
      {
        return Ok(None);
      }

      // Some applications spawn top-level windows for menus that
      // should be ignored. This includes the autocomplete popup in
      // Notepad++ and title bar menu in Keepass. Although not
      // foolproof, these can typically be identified by having an
      // owner window and no title bar.
      if native_window.has_owner_window()
        && !native_window.has_window_style(WS_CAPTION)
      {
        return Ok(None);
      }
    }
  }

  Ok(Some(native_properties))
}

fn create_window(
  native_window: NativeWindow,
  native_properties: NativeWindowProperties,
  target_parent: Option<Container>,
  cursor_position: Option<&Point>,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<WindowContainer> {
  let nearest_monitor = state
    .nearest_monitor(&native_window)
    .context("No nearest monitor.")?;

  let nearest_workspace = nearest_monitor
    .displayed_workspace()
    .context("No nearest workspace.")?;

  let gaps_config = config.value.gaps.clone();
  let window_state =
    window_state_to_create(&native_properties, &nearest_monitor, config)?;

  // Attach the new window as the first child of the target parent (if
  // provided), otherwise, add it to the workspace given by the `spawn_on`
  // config option. The dwindle layout picks its own position when only
  // the workspace is provided.
  let (target_parent, target_index) = match target_parent {
    Some(Container::Workspace(workspace))
      if config.is_dwindle_layout() =>
    {
      insertion_target(&window_state, &workspace, config)?
    }
    Some(parent) => (parent, 0),
    None => {
      let workspace = spawn_workspace(
        &native_properties,
        &nearest_monitor,
        cursor_position,
        state,
        config,
      )?;

      insertion_target(&window_state, &workspace, config)?
    }
  };

  let target_workspace =
    target_parent.workspace().context("No target workspace.")?;

  let prefers_centered = config
    .value
    .window_behavior
    .state_defaults
    .floating
    .centered;

  // Calculate where window should be placed when floating is enabled. Use
  // the original width/height of the window and optionally position it in
  // the center of the workspace.
  let is_same_workspace = nearest_workspace.id() == target_workspace.id();
  let floating_placement = {
    let placement = if !is_same_workspace || prefers_centered {
      native_properties
        .frame
        .translate_to_center(&target_workspace.to_rect()?)
    } else {
      native_properties.frame.clone()
    };

    // Clamp the window size to be within the workspace's outer gaps. 10px
    // is arbitrary - helps differentiate from tiling windows.
    let max_workspace_rect = target_workspace.max_workspace_rect()?;
    placement.clamp_size(
      max_workspace_rect.width() - 10,
      max_workspace_rect.height() - 10,
    )
  };

  // Window has no border delta unless it's later changed via the
  // `adjust_borders` command.
  let border_delta = RectDelta::zero();

  let window_container: WindowContainer = match window_state {
    WindowState::Tiling => TilingWindow::new(
      None,
      native_window,
      native_properties,
      None,
      border_delta,
      floating_placement,
      false,
      gaps_config,
      Vec::new(),
      None,
    )
    .into(),
    _ => NonTilingWindow::new(
      None,
      native_window,
      native_properties,
      window_state,
      None,
      border_delta,
      None,
      floating_placement,
      !prefers_centered,
      Vec::new(),
      None,
    )
    .into(),
  };

  attach_container(
    &window_container.clone().into(),
    &target_parent,
    Some(target_index),
  )?;

  // The OS might spawn the window on a different monitor to the target
  // parent, so adjustments might need to be made because of DPI.
  if nearest_monitor
    .has_dpi_difference(&window_container.clone().into())?
  {
    window_container.set_has_pending_dpi_adjustment(true);
  }

  Ok(window_container)
}

/// Gets the initial state for a window based on its native state.
///
/// Note that maximized windows are initialized as tiling.
fn window_state_to_create(
  native_properties: &NativeWindowProperties,
  nearest_monitor: &Monitor,
  config: &UserConfig,
) -> anyhow::Result<WindowState> {
  if native_properties.is_minimized {
    return Ok(WindowState::Minimized);
  }

  let nearest_workspace = nearest_monitor
    .displayed_workspace()
    .context("No workspace.")?;

  // Only initialize as fullscreen if the window *exceeds* the workspace
  // bounds (due to the 1px inset).
  //
  // For example, with 0px outer gaps and a window that covers the entire
  // workspace, it would still not be initialized as fullscreen. The window
  // needs to be within the workspace's outer gaps by at least 1px on each
  // side.
  //
  // On Windows, ordinary windows can also reopen at a saved size that
  // covers the monitor (e.g. if there's no taskbar). These keep their
  // sizing border (`WS_THICKFRAME`), whereas fullscreen windows are
  // borderless.
  let has_sizing_border =
    cfg!(target_os = "windows") && native_properties.is_resizable;

  if !native_properties.is_maximized
    && !has_sizing_border
    && native_properties
      .frame
      .inset(1)
      .contains_rect(&nearest_workspace.max_workspace_rect()?)
  {
    return Ok(WindowState::Fullscreen(
      config
        .value
        .window_behavior
        .state_defaults
        .fullscreen
        .clone(),
    ));
  }

  // Initialize windows that can't be resized as floating.
  if !native_properties.is_resizable {
    return Ok(WindowState::Floating(
      config.value.window_behavior.state_defaults.floating.clone(),
    ));
  }

  Ok(WindowState::default_from_config(&config.value))
}

/// Gets the workspace to create a new window in, based on the `spawn_on`
/// config option.
///
/// Windows with a window rule that decides where they go always start in
/// the focused workspace, so that focus stays there once the rule has run.
fn spawn_workspace(
  native_properties: &NativeWindowProperties,
  nearest_monitor: &Monitor,
  cursor_position: Option<&Point>,
  state: &WmState,
  config: &UserConfig,
) -> anyhow::Result<Workspace> {
  let spawn_on = if config.has_placement_rule(native_properties) {
    SpawnTarget::Focused
  } else {
    config.value.window_behavior.spawn_on
  };

  let monitor = match spawn_on {
    SpawnTarget::Focused => state
      .focused_container()
      .context("No focused container.")?
      .monitor()
      .context("No focused monitor.")?,
    SpawnTarget::Cursor => cursor_position
      .and_then(|position| state.monitor_at_point(position))
      .unwrap_or_else(|| nearest_monitor.clone()),
    SpawnTarget::WindowMonitor => nearest_monitor.clone(),
  };

  monitor
    .displayed_workspace()
    .context("No displayed workspace.")
}

/// Gets where to insert a new window in the given workspace.
///
/// Tiling windows go next to the last focused tiling window if there is
/// one. All other windows are appended to the workspace.
///
/// Returns tuple of (parent container, insertion index).
fn insertion_target(
  window_state: &WindowState,
  workspace: &Workspace,
  config: &UserConfig,
) -> anyhow::Result<(Container, usize)> {
  if *window_state == WindowState::Tiling {
    tiling_insertion_target(workspace, config)
  } else {
    Ok((workspace.clone().into(), workspace.child_count()))
  }
}

#[cfg(test)]
mod tests {
  use std::mem::ManuallyDrop;

  use wm_common::WindowState;
  use wm_platform::{NativeWindow, Point, Rect};

  use super::insert_window;
  use crate::{
    commands::container::set_focused_descendant,
    models::{
      Monitor, NativeWindowProperties, TilingWindow, WindowContainer,
      Workspace,
    },
    test_utils::{mock_bounds, MOCK_MONITOR_HEIGHT, MOCK_MONITOR_WIDTH},
    traits::{CommonGetters, WindowGetters},
    user_config::UserConfig,
    wm_state::WmState,
  };

  const ON_SECOND_MONITOR: Point = Point {
    x: MOCK_MONITOR_WIDTH + 100,
    y: 100,
  };

  /// Creates a state with a workspace and tiling window on each of two
  /// adjacent monitors, where the first one has focus.
  ///
  /// Mock windows always have the first monitor as nearest monitor.
  fn two_monitors() -> ManuallyDrop<WmState> {
    let monitor = |name: &str, title: &str, x| {
      let bounds =
        Rect::from_xy(x, 0, MOCK_MONITOR_WIDTH, MOCK_MONITOR_HEIGHT);

      Monitor::mock()
        .bounds(bounds.clone())
        .working_area(bounds)
        .workspaces(vec![Workspace::mock()
          .name(name.to_string())
          .tiling_containers(vec![TilingWindow::mock()
            .title(title.to_string())
            .call()
            .into()])
          .call()])
        .call()
    };

    WmState::mock(vec![
      monitor("1", "a", 0),
      monitor("2", "b", MOCK_MONITOR_WIDTH),
    ])
  }

  fn open(
    properties: NativeWindowProperties,
    cursor_position: Option<&Point>,
    state: &mut WmState,
    config: &mut UserConfig,
  ) {
    insert_window(
      NativeWindow::mock(),
      properties,
      None,
      cursor_position,
      state,
      config,
    )
    .unwrap();
  }

  fn new_window() -> NativeWindowProperties {
    NativeWindowProperties::mock()
      .title("new".to_string())
      .process_name("app".to_string())
      .call()
  }

  fn focused_title(state: &WmState) -> String {
    let focused = state.focused_container().unwrap();
    let window: WindowContainer = focused.as_window_container().unwrap();
    window.native_properties().title
  }

  #[test]
  fn spawns_on_focused_workspace_by_default() {
    let mut state = two_monitors();
    let mut config = UserConfig::mock("{}");

    open(
      new_window(),
      Some(&ON_SECOND_MONITOR),
      &mut state,
      &mut config,
    );

    assert_eq!(state.workspace_layout("1"), "H[a new]");
    assert_eq!(state.workspace_layout("2"), "H[b]");
  }

  #[test]
  fn spawns_on_cursor_monitor_and_moves_focus() {
    let mut state = two_monitors();
    let mut config =
      UserConfig::mock("window_behavior: { spawn_on: 'cursor' }");
    assert_eq!(focused_title(&state), "a");

    open(
      new_window(),
      Some(&ON_SECOND_MONITOR),
      &mut state,
      &mut config,
    );

    assert_eq!(state.workspace_layout("1"), "H[a]");
    assert_eq!(state.workspace_layout("2"), "H[b new]");
    assert_eq!(focused_title(&state), "new");
    assert!(state.pending_sync.needs_focus_update());
  }

  #[test]
  fn falls_back_to_nearest_monitor_without_cursor() {
    let mut state = two_monitors();
    let mut config =
      UserConfig::mock("window_behavior: { spawn_on: 'cursor' }");

    let window = state.window_by_title("b");
    set_focused_descendant(&window.into(), None);

    open(new_window(), None, &mut state, &mut config);
    assert_eq!(state.workspace_layout("1"), "H[a new]");
  }

  #[test]
  fn spawns_on_monitor_of_window() {
    let mut state = two_monitors();
    let mut config =
      UserConfig::mock("window_behavior: { spawn_on: 'window_monitor' }");

    let window = state.window_by_title("b");
    set_focused_descendant(&window.into(), None);

    open(
      new_window(),
      Some(&ON_SECOND_MONITOR),
      &mut state,
      &mut config,
    );

    assert_eq!(state.workspace_layout("1"), "H[a new]");
    assert_eq!(state.workspace_layout("2"), "H[b]");
    assert_eq!(focused_title(&state), "new");
  }

  #[test]
  fn window_rules_take_precedence_over_cursor() {
    for (command, layout) in
      [("move --workspace 3", "H[new]"), ("ignore", "H[]")]
    {
      let mut state = two_monitors();
      let mut config = UserConfig::mock(&format!(
        "
        window_behavior: {{ spawn_on: 'cursor' }}
        workspaces: [{{ name: '1' }}, {{ name: '2' }}, {{ name: '3' }}]
        window_rules:
          - commands: ['{command}']
            match: [{{ window_process: {{ equals: 'app' }} }}]
        "
      ));

      open(
        new_window(),
        Some(&ON_SECOND_MONITOR),
        &mut state,
        &mut config,
      );

      assert_eq!(state.workspace_layout("1"), "H[a]");
      assert_eq!(state.workspace_layout("2"), "H[b]");
      assert_eq!(focused_title(&state), "a");

      if let Some(workspace) = state.workspace_by_name("3") {
        assert_eq!(crate::test_utils::layout(&workspace.into()), layout);
      }
    }
  }

  #[test]
  fn dwindle_splits_window_on_cursor_monitor() {
    let mut state = two_monitors();
    let mut config = UserConfig::mock(
      "window_behavior: { spawn_on: 'cursor', tiling_layout: 'dwindle' }",
    );

    for _ in 0..2 {
      open(
        new_window(),
        Some(&ON_SECOND_MONITOR),
        &mut state,
        &mut config,
      );
    }

    assert_eq!(state.workspace_layout("2"), "H[b V[new new]]");
  }

  /// Existing windows are given an explicit workspace on startup.
  #[test]
  fn inserts_into_target_workspace() {
    for (tiling_layout, expected) in
      [("default", "H[new b]"), ("dwindle", "H[b new]")]
    {
      let mut state = two_monitors();
      let mut config = UserConfig::mock(&format!(
        "window_behavior: {{ tiling_layout: '{tiling_layout}' }}"
      ));

      let workspace = state.workspace_by_name("2").unwrap();

      insert_window(
        NativeWindow::mock(),
        new_window(),
        Some(workspace.into()),
        None,
        &mut state,
        &mut config,
      )
      .unwrap();

      assert_eq!(state.workspace_layout("2"), expected);
    }
  }

  /// Opens a window that covers the entire monitor.
  fn state_when_covering_monitor(
    is_resizable: bool,
    config: &str,
  ) -> WindowState {
    let mut state = two_monitors();
    let mut config = UserConfig::mock(config);

    for workspace in state.workspaces() {
      workspace.set_gaps_config(config.value.gaps.clone());
    }

    let properties = NativeWindowProperties::mock()
      .title("new".to_string())
      .process_name("app".to_string())
      .frame(mock_bounds())
      .is_resizable(is_resizable)
      .call();

    open(properties, None, &mut state, &mut config);
    state.window_by_title("new").state()
  }

  const GAPS: &str = "gaps: { outer_gap: { top: '10px', right: '10px', \
                      bottom: '10px', left: '10px' } }";

  #[test]
  #[cfg(target_os = "windows")]
  fn window_with_sizing_border_is_not_fullscreen() {
    assert_eq!(
      state_when_covering_monitor(true, GAPS),
      WindowState::Tiling
    );
  }

  #[test]
  fn borderless_window_is_fullscreen() {
    assert!(matches!(
      state_when_covering_monitor(false, GAPS),
      WindowState::Fullscreen(_)
    ));
  }

  #[test]
  fn window_rule_can_force_fullscreen() {
    let config = format!(
      "{GAPS}
window_rules:
  - commands: ['set-fullscreen']
    match: [{{ window_process: {{ equals: 'app' }} }}]"
    );

    assert!(matches!(
      state_when_covering_monitor(true, &config),
      WindowState::Fullscreen(_)
    ));
  }
}
