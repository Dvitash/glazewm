use anyhow::Context;
#[cfg(target_os = "windows")]
use wm_common::WindowEffectConfig;
use wm_common::{
  CursorJumpTrigger, DisplayState, HideCorner, HideMethod, UniqueExt,
  WindowState, WmEvent,
};
#[cfg(target_os = "windows")]
use wm_platform::NativeWindowWindowsExt;
#[cfg(target_os = "windows")]
use wm_platform::{CornerStyle, OpacityValue};
use wm_platform::{Rect, WindowZOrder};

use crate::{
  models::{Container, WindowContainer},
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn platform_sync(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let focused_container =
    state.focused_container().context("No focused container.")?;

  if state.pending_sync.needs_focus_update() {
    sync_focus(&focused_container, state)?;
  }

  if !state.pending_sync.containers_to_redraw().is_empty()
    || !state.pending_sync.workspaces_to_reorder().is_empty()
  {
    redraw_containers(&focused_container, state, config)?;
  }

  if state.pending_sync.needs_cursor_jump()
    && config.value.general.cursor_jump.enabled
  {
    jump_cursor(focused_container.clone(), state, config)?;
  }

  if state.pending_sync.needs_focused_effect_update()
    || state.pending_sync.needs_all_effects_update()
  {
    // Keep reference to the previous window that had focus effects
    // applied.
    let prev_effects_window = state.prev_effects_window.clone();

    if let Ok(window) = focused_container.as_window_container() {
      apply_window_effects(&window, true, config);
      state.prev_effects_window = Some(window.clone());
    } else {
      state.prev_effects_window = None;
    }

    // Get windows that should have the unfocused border applied to them.
    // For the sake of performance, we only update the border of the
    // previously focused window. If the `reset_window_effects` flag is
    // passed, the unfocused border is applied to all unfocused windows.
    let unfocused_windows =
      if state.pending_sync.needs_all_effects_update() {
        state.windows()
      } else {
        prev_effects_window.into_iter().collect()
      }
      .into_iter()
      .filter(|window| window.id() != focused_container.id());

    for window in unfocused_windows {
      apply_window_effects(&window, false, config);
    }
  }

  state.pending_sync.clear();

  Ok(())
}

fn sync_focus(
  focused_container: &Container,
  state: &mut WmState,
) -> anyhow::Result<()> {
  let native_window = focused_container.as_window_container().ok();

  // Sets focus to the appropriate target:
  // - If the container is a window, focuses that window.
  // - If the container is a workspace, "resets" focus by focusing the
  //   desktop window.
  //
  // In either case, a `PlatformEvent::WindowFocused` event is subsequently
  // triggered.
  let result = if let Some(window) = native_window {
    tracing::info!("Setting focus to window: {window}");
    window.native().focus()
  } else {
    tracing::info!("Setting focus to the desktop window.");
    state.dispatcher.reset_focus()
  };

  if let Err(err) = result {
    tracing::warn!("Failed to set focus: {}", err);
  }

  state.emit_event(WmEvent::FocusChanged {
    focused_container: focused_container.to_dto()?,
  });

  Ok(())
}

/// Finds windows that should be brought to the top of their workspace's
/// z-order.
///
/// Windows are brought to front if they match the focused window's state
/// (floating/tiling) and any of these conditions are met:
///  * Focus has changed to a different window.
///  * Focused window's state has changed (e.g. tiling -> floating).
///  * Focused window has moved to a different workspace.
fn windows_to_bring_to_front(
  focused_container: &Container,
  state: &WmState,
) -> anyhow::Result<Vec<WindowContainer>> {
  let focused_workspace =
    focused_container.workspace().context("No workspace.")?;

  // Add focused workspace if there's been a focus change.
  let workspaces_to_reorder = state
    .pending_sync
    .workspaces_to_reorder()
    .iter()
    .chain(
      state
        .pending_sync
        .needs_focus_update()
        .then_some(&focused_workspace),
    )
    .unique_by(|workspace| workspace.id());

  // Bring forward windows that match the focused state. Only do this for
  // tiling/floating windows.
  let windows_to_bring_to_front = workspaces_to_reorder
    .flat_map(|workspace| {
      let focused_descendant = workspace
        .descendant_focus_order()
        .next()
        .and_then(|container| container.as_window_container().ok());

      match focused_descendant {
        Some(focused_descendant) => workspace
          .descendants()
          .filter_map(|descendant| descendant.as_window_container().ok())
          .filter(|window| {
            let is_floating_or_tiling = matches!(
              window.state(),
              WindowState::Floating(_) | WindowState::Tiling
            );

            is_floating_or_tiling
              && window.state().is_same_state(&focused_descendant.state())
          })
          .collect(),
        None => vec![],
      }
    })
    .collect::<Vec<_>>();

  Ok(windows_to_bring_to_front)
}

/// Metadata for a single window queued for a redraw pass.
struct RedrawWindow<'a> {
  window: &'a WindowContainer,
  hide_corner: HideCorner,
  z_order: WindowZOrder,
  is_visible: bool,
}

/// Orders windows for redraw so displayed workspaces are processed before
/// hidden workspaces, while preserving reverse focus order within each
/// group.
///
/// Within each group, the least recently focused window is processed first
/// and the most recently focused window is processed last so z-order
/// stacking places the focused window on top.
fn order_windows_to_update<'a>(
  windows_to_redraw: &'a [WindowContainer],
  windows_to_bring_to_front: &'a [WindowContainer],
  descendant_focus_order: &[Container],
) -> Vec<&'a WindowContainer> {
  let mut windows = windows_to_redraw
    .iter()
    .chain(windows_to_bring_to_front)
    .unique_by(|window| window.id())
    .collect::<Vec<_>>();

  windows.sort_by_key(|window| {
    let is_displayed = window
      .workspace()
      .is_some_and(|workspace| workspace.is_displayed());

    let focus_position = descendant_focus_order
      .iter()
      .position(|order| order.id() == window.id());

    (is_displayed, focus_position)
  });

  windows.reverse();
  windows
}

#[allow(clippy::too_many_lines)]
fn redraw_containers(
  focused_container: &Container,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let windows_to_redraw = state.windows_to_redraw();
  let windows_to_bring_to_front =
    windows_to_bring_to_front(focused_container, state)?;

  let descendant_focus_order = state
    .root_container
    .descendant_focus_order()
    .collect::<Vec<_>>();

  let windows_to_update = order_windows_to_update(
    &windows_to_redraw,
    &windows_to_bring_to_front,
    &descendant_focus_order,
  );

  // Get monitors by their optimal hide corner.
  let monitors_by_hide_corner = state.monitors_by_hide_corner();

  let mut redraw_entries = Vec::with_capacity(windows_to_redraw.len());

  for window in windows_to_update {
    let should_bring_to_front = windows_to_bring_to_front.contains(window);

    let workspace =
      window.workspace().context("Window has no workspace.")?;

    let monitor = window.monitor().context("No monitor.")?;
    let hide_corner = monitors_by_hide_corner
      .iter()
      .find(|(m, _)| m.id() == monitor.id())
      .map(|(_, hide_corner)| hide_corner)
      .context("Monitor not found in hide corner map.")?;

    // Whether the window should be shown above all other windows.
    let z_order = match window.state() {
      WindowState::Floating(config) if config.shown_on_top => {
        WindowZOrder::TopMost
      }
      WindowState::Fullscreen(config) if config.shown_on_top => {
        WindowZOrder::TopMost
      }
      _ if should_bring_to_front => {
        let focused_descendant = workspace
          .descendant_focus_order()
          .next()
          .and_then(|container| container.as_window_container().ok());

        if let Some(focused_descendant) = focused_descendant {
          if window.id() == focused_descendant.id() {
            WindowZOrder::Normal
          } else {
            WindowZOrder::AfterWindow(focused_descendant.native().id())
          }
        } else {
          WindowZOrder::Normal
        }
      }
      _ => WindowZOrder::Normal,
    };

    // Set the z-order of the window.
    //
    // NOTE: macOS doesn't have a robust public API for setting the z-order
    // of a window. See `NativeWindow::raise` for more details.
    #[cfg(target_os = "windows")]
    if should_bring_to_front && !windows_to_redraw.contains(window) {
      tracing::info!("Updating window z-order: {window}");

      if let Err(err) = window.native().set_z_order(&z_order) {
        tracing::warn!("Failed to set window z-order: {}", err);
      }
    }

    // Skip updating the window's position if it only required a z-order
    // change.
    if !windows_to_redraw.contains(window) {
      continue;
    }

    // Transition display state depending on whether window will be
    // shown or hidden.
    window.set_display_state(
      match (window.display_state(), workspace.is_displayed()) {
        (DisplayState::Hidden | DisplayState::Hiding, true) => {
          DisplayState::Showing
        }
        (DisplayState::Shown | DisplayState::Showing, false) => {
          DisplayState::Hiding
        }
        _ => window.display_state(),
      },
    );

    let is_visible = matches!(
      window.display_state(),
      DisplayState::Showing | DisplayState::Shown
    );

    #[cfg(target_os = "windows")]
    if !is_visible || window.state() != WindowState::Tiling {
      state.cancel_browser_start(window);
    }

    redraw_entries.push(RedrawWindow {
      window,
      hide_corner: *hide_corner,
      z_order,
      is_visible,
    });
  }

  #[cfg(target_os = "windows")]
  if config.value.general.hide_method == HideMethod::PlaceInCorner {
    for entry in &redraw_entries {
      if let Err(err) = reposition_window(
        entry.window,
        entry.hide_corner,
        &entry.z_order,
        entry.is_visible,
        config,
      ) {
        tracing::warn!("Failed to set window position: {}", err);
      }
    }
  } else {
    // 1. Position and z-order windows on displayed workspaces while
    //    newly-shown windows are still cloaked or hidden.
    for entry in redraw_entries.iter().filter(|entry| entry.is_visible) {
      if let Err(err) =
        reposition_window_bounds(entry.window, &entry.z_order, true)
      {
        tracing::warn!("Failed to set window position: {}", err);
      }
    }

    // 2. Reveal all target-workspace windows back-to-back before hiding
    //    the previous workspace so the desktop wallpaper never flashes in
    //    between.
    for entry in redraw_entries
      .iter()
      .filter(|entry| entry.is_visible && entry.window.active_drag().is_none())
    {
      if let Err(err) = set_window_visibility(entry.window, true, config) {
        tracing::warn!("Failed to show window: {}", err);
      }
    }

    // 3. Hide all previous-workspace windows back-to-back immediately
    //    after target windows are visible.
    for entry in redraw_entries.iter().filter(|entry| {
      !entry.is_visible && entry.window.active_drag().is_none()
    }) {
      if let Err(err) = set_window_visibility(entry.window, false, config)
      {
        tracing::warn!("Failed to hide window: {}", err);
      }
    }

    // 4. Reposition hidden windows after they are invisible, without
    //    disturbing the visible workspace's z-order.
    for entry in redraw_entries.iter().filter(|entry| !entry.is_visible) {
      if let Err(err) =
        reposition_window_bounds(entry.window, &entry.z_order, false)
      {
        tracing::warn!("Failed to set window position: {}", err);
      }
    }
  }

  #[cfg(not(target_os = "windows"))]
  for entry in &redraw_entries {
    if let Err(err) = reposition_window(
      entry.window,
      entry.hide_corner,
      &entry.z_order,
      entry.is_visible,
      config,
    ) {
      tracing::warn!("Failed to set window position: {}", err);
    }
  }

  // Apply fullscreen and taskbar shell updates after all visibility
  // transitions complete so Explorer COM IPC never stalls between
  // showing and hiding workspaces.
  #[cfg(target_os = "windows")]
  for entry in &redraw_entries {
    let window = entry.window;

    // Whether the window is either transitioning to or from fullscreen.
    // TODO: This check can be improved since `prev_state` can be
    // fullscreen without it needing to be marked as not fullscreen.
    let is_transitioning_fullscreen =
      match (window.prev_state(), window.state()) {
        (Some(_), WindowState::Fullscreen(s)) if !s.maximized => true,
        (Some(WindowState::Fullscreen(_)), _) => true,
        _ => false,
      };

    if is_transitioning_fullscreen {
      if let Err(err) = window.native().mark_fullscreen(matches!(
        window.state(),
        WindowState::Fullscreen(_)
      )) {
        tracing::warn!("Failed to mark window as fullscreen: {}", err);
      }
    }

    // Skip setting taskbar visibility if the window is hidden (has no
    // effect). Since cloaked windows are normally always visible in the
    // taskbar, we only need to set visibility if `show_all_in_taskbar` is
    // `false`.
    if config.value.general.hide_method == HideMethod::Cloak
      && !config.value.general.show_all_in_taskbar
      && matches!(
        window.display_state(),
        DisplayState::Showing | DisplayState::Hiding
      )
    {
      if let Err(err) =
        window.native().set_taskbar_visibility(entry.is_visible)
      {
        tracing::warn!("Failed to set taskbar visibility: {}", err);
      }
    }
  }

  Ok(())
}

/// Repositions a window for `HideMethod::PlaceInCorner` (and macOS).
fn reposition_window(
  window: &WindowContainer,
  hide_corner: HideCorner,
  // LINT: `z_order` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  z_order: &WindowZOrder,
  is_visible: bool,
  config: &UserConfig,
) -> anyhow::Result<()> {
  // For `HideMethod::PlaceInCorner`, we need to reposition hidden windows
  // to the corner of the monitor.
  if config.value.general.hide_method == HideMethod::PlaceInCorner
    && !is_visible
  {
    const VISIBLE_SLIVER: i32 = 1;

    let monitor_rect = window
      .monitor()
      .context("No monitor.")?
      .native_properties()
      .working_area;

    let frame = window.native_properties().frame;

    let position_y = monitor_rect.bottom - VISIBLE_SLIVER;
    let position_x = match hide_corner {
      HideCorner::BottomLeft => {
        monitor_rect.left + VISIBLE_SLIVER - frame.width()
      }
      HideCorner::BottomRight => monitor_rect.right - VISIBLE_SLIVER,
    };

    // Even though the window size is unchanged, `NativeWindow::set_frame`
    // is used instead of `NativeWindow::reposition` because the latter
    // resulted in occasional incorrect positionings on macOS.
    window.native().set_frame(&Rect::from_xy(
      position_x,
      position_y,
      frame.width(),
      frame.height(),
    ))?;

    return Ok(());
  }

  #[cfg(target_os = "macos")]
  {
    let rect = window
      .to_rect()?
      .apply_delta(&window.total_border_delta()?, None);

    if window.active_drag().is_some() {
      window.native().resize(rect.width(), rect.height())?;
    } else {
      window.native().set_frame(&rect)?;
    }
  }

  #[cfg(target_os = "windows")]
  {
    reposition_window_bounds(window, z_order, is_visible)?;

    if window.active_drag().is_none() {
      set_window_visibility(window, is_visible, config)?;
    }
  }

  Ok(())
}

/// Applies position, size, restore/minimize/maximize state, and z-order to
/// a Windows native window without changing its cloak or show state.
#[cfg(target_os = "windows")]
fn reposition_window_bounds(
  window: &WindowContainer,
  z_order: &WindowZOrder,
  is_visible: bool,
) -> anyhow::Result<()> {
  use wm_platform::{
    SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOSENDCHANGING, SWP_NOZORDER, WS_MAXIMIZEBOX,
  };

  let rect = window
    .to_rect()?
    .apply_delta(&window.total_border_delta()?, None);

  if window.active_drag().is_some() {
    window.native().resize(rect.width(), rect.height())?;
    return Ok(());
  }

  // Restore window if it's minimized/maximized and shouldn't be. This
  // is needed to be able to move and resize it.
  let should_restore = match &window.state() {
    // Need to restore window if transitioning from maximized
    // fullscreen to non-maximized fullscreen.
    WindowState::Fullscreen(fullscreen) => {
      !fullscreen.maximized && window.native().is_maximized()?
    }
    // No need to restore window if it'll be minimized. Transitioning
    // from maximized to minimized works without having to
    // restore.
    WindowState::Minimized => false,
    _ => {
      window.native().is_minimized()? || window.native().is_maximized()?
    }
  };

  if should_restore {
    // Restoring to position has the same effect as `ShowWindow` with
    // `SW_RESTORE`, but doesn't cause a flicker.
    window.native().restore(Some(&rect))?;
  }

  let mut swp_flags = SWP_NOACTIVATE
    | SWP_NOCOPYBITS
    | SWP_NOSENDCHANGING
    | SWP_ASYNCWINDOWPOS;

  // Hidden windows must not alter the z-order of visible windows.
  if !is_visible {
    swp_flags |= SWP_NOZORDER;
  }

  match &window.state() {
    WindowState::Minimized => {
      if !window.native().is_minimized()? {
        window.native().minimize()?;
      }
    }
    WindowState::Fullscreen(fullscreen)
      if fullscreen.maximized
        && window.native().has_window_style(WS_MAXIMIZEBOX) =>
    {
      if !window.native().is_maximized()? {
        window.native().maximize()?;
      }

      window.native().set_window_pos(z_order, &rect, swp_flags)?;
    }
    _ => {
      swp_flags |= SWP_FRAMECHANGED;

      window.native().set_window_pos(z_order, &rect, swp_flags)?;

      // When there's a mismatch between the DPI of the monitor and the
      // window, the window might be sized incorrectly after the first
      // move. If we set the position twice, inconsistencies after the
      // first move are resolved.
      if window.has_pending_dpi_adjustment() {
        window.native().set_window_pos(z_order, &rect, swp_flags)?;
      }
    }
  }

  Ok(())
}

/// Applies the configured visibility method (cloak or show/hide) to a
/// Windows native window.
#[cfg(target_os = "windows")]
fn set_window_visibility(
  window: &WindowContainer,
  is_visible: bool,
  config: &UserConfig,
) -> anyhow::Result<()> {
  if config.value.general.hide_method == HideMethod::Cloak {
    window.native().set_cloaked(!is_visible)?;
  } else if is_visible {
    window.native().show()?;
  } else {
    window.native().hide()?;
  }

  Ok(())
}

fn jump_cursor(
  focused_container: Container,
  state: &WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let cursor_jump = &config.value.general.cursor_jump;

  let jump_target = match cursor_jump.trigger {
    CursorJumpTrigger::WindowFocus => Some(focused_container),
    CursorJumpTrigger::MonitorFocus => {
      let target_monitor =
        focused_container.monitor().context("No monitor.")?;

      let cursor_monitor = state
        .dispatcher
        .cursor_position()
        .ok()
        .and_then(|pos| state.monitor_at_point(&pos));

      // Jump to the target monitor if the cursor is not already on it.
      cursor_monitor
        .filter(|monitor| monitor.id() != target_monitor.id())
        .map(|_| target_monitor.into())
    }
  };

  if let Some(jump_target) = jump_target {
    let center = jump_target.to_rect()?.center_point();

    if let Err(err) = state.dispatcher.set_cursor_position(&center) {
      tracing::warn!("Failed to set cursor position: {}", err);
    }
  }

  Ok(())
}

fn apply_window_effects(
  // LINT: `window` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  window: &WindowContainer,
  is_focused: bool,
  config: &UserConfig,
) {
  let window_effects = &config.value.window_effects;

  // LINT: `effect_config` is only used on Windows.
  #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
  let effect_config = if is_focused {
    &window_effects.focused_window
  } else {
    &window_effects.other_windows
  };

  // Skip if both focused + non-focused window effects are disabled.
  #[cfg(target_os = "windows")]
  if window_effects.focused_window.border.enabled
    || window_effects.other_windows.border.enabled
  {
    apply_border_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.hide_title_bar.enabled
    || window_effects.other_windows.hide_title_bar.enabled
  {
    apply_hide_title_bar_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.corner_style.enabled
    || window_effects.other_windows.corner_style.enabled
  {
    apply_corner_effect(window, effect_config);
  }

  #[cfg(target_os = "windows")]
  if window_effects.focused_window.transparency.enabled
    || window_effects.other_windows.transparency.enabled
  {
    apply_transparency_effect(window, effect_config);
  }
}

#[cfg(target_os = "windows")]
fn apply_border_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let border_color = if effect_config.border.enabled {
    Some(&effect_config.border.color)
  } else {
    None
  };

  _ = window.native().set_border_color(border_color);

  let native = window.native().clone();
  let border_color = border_color.cloned();

  // Re-apply border color after a short delay to better handle
  // windows that change it themselves.
  tokio::task::spawn(async move {
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    _ = native.set_border_color(border_color.as_ref());
  });
}

#[cfg(target_os = "windows")]
fn apply_hide_title_bar_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  _ = window
    .native()
    .set_title_bar_visibility(!effect_config.hide_title_bar.enabled);
}

#[cfg(target_os = "windows")]
fn apply_corner_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let corner_style = if effect_config.corner_style.enabled {
    &effect_config.corner_style.style
  } else {
    &CornerStyle::Default
  };

  _ = window.native().set_corner_style(corner_style);
}

#[cfg(target_os = "windows")]
fn apply_transparency_effect(
  window: &WindowContainer,
  effect_config: &WindowEffectConfig,
) {
  let transparency = if effect_config.transparency.enabled {
    &effect_config.transparency.opacity
  } else {
    // Reset the transparency to default.
    &OpacityValue::from_alpha(u8::MAX)
  };

  _ = window.native().set_transparency(transparency);
}

#[cfg(test)]
mod tests {
  use super::order_windows_to_update;
  use crate::{
    commands::container::{attach_container, set_focused_descendant},
    models::{
      Monitor, RootContainer, TilingWindow, WindowContainer, Workspace,
    },
    traits::CommonGetters,
  };

  #[test]
  fn orders_displayed_workspace_windows_before_hidden_ones() {
    let root = RootContainer::new();

    let old_focused = TilingWindow::mock().title("old_focused".into()).call();
    let old_secondary =
      TilingWindow::mock().title("old_secondary".into()).call();
    let new_focused = TilingWindow::mock().title("new_focused".into()).call();
    let new_secondary =
      TilingWindow::mock().title("new_secondary".into()).call();

    let old_workspace = Workspace::mock()
      .name("1".into())
      .tiling_containers(vec![
        old_focused.clone().into(),
        old_secondary.clone().into(),
      ])
      .call();

    let new_workspace = Workspace::mock()
      .name("2".into())
      .tiling_containers(vec![
        new_focused.clone().into(),
        new_secondary.clone().into(),
      ])
      .call();

    let monitor = Monitor::mock()
      .workspaces(vec![old_workspace.clone(), new_workspace.clone()])
      .call();

    attach_container(&monitor.into(), &root.clone().into(), None).unwrap();

    // Establish focus order inside each workspace, then switch to
    // `new_workspace` so `new_workspace` becomes displayed and
    // `old_workspace` becomes hidden.
    set_focused_descendant(&old_secondary.clone().into(), None);
    set_focused_descendant(&old_focused.clone().into(), None);
    set_focused_descendant(&new_secondary.clone().into(), None);
    set_focused_descendant(&new_focused.clone().into(), None);

    assert!(new_workspace.is_displayed());
    assert!(!old_workspace.is_displayed());

    let windows_to_redraw: Vec<WindowContainer> = vec![
      old_focused.clone().into(),
      old_secondary.clone().into(),
      new_focused.clone().into(),
      new_secondary.clone().into(),
    ];
    let windows_to_bring_to_front: Vec<WindowContainer> =
      vec![new_focused.clone().into(), new_secondary.clone().into()];
    let focus_order = root.descendant_focus_order().collect::<Vec<_>>();

    let ordered = order_windows_to_update(
      &windows_to_redraw,
      &windows_to_bring_to_front,
      &focus_order,
    );

    let ordered_ids: Vec<_> =
      ordered.iter().map(|window| window.id()).collect();

    assert_eq!(
      ordered_ids,
      vec![
        new_secondary.id(),
        new_focused.id(),
        old_secondary.id(),
        old_focused.id(),
      ]
    );
  }
}

