use anyhow::Context;
use wm_common::try_warn;
#[cfg(target_os = "windows")]
use wm_platform::NativeWindowWindowsExt;
use wm_platform::{MouseButton, MouseEvent, NativeWindow, Point};

#[cfg(target_os = "macos")]
use crate::events::handle_window_moved_or_resized_end;
use crate::{
  commands::container::set_focused_descendant,
  models::{Container, NativeWindowProperties, WindowContainer},
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn handle_mouse_move(
  event: &MouseEvent,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  // Ignore mouse move events if the WM is paused. The mouse listener
  // should anyways be disabled when the WM is paused, but this is just in
  // case any events slipped through while disabling.
  if state.is_paused {
    return Ok(());
  }

  // On macOS, detect when a window drag operation has ended by listening
  // to the release of left click.
  //
  // This cannot be used for Windows, since it leads to race conditions
  // where the mouse event comes in before the `MovedOrResized` event with
  // `is_interactive_end`. For example, if the user drags to maximize a
  // window, the WS_MAXIMIZED state is sometimes set after the mouse event.
  #[cfg(target_os = "macos")]
  if let MouseEvent::ButtonUp { button, .. } = event {
    if *button == MouseButton::Left {
      let active_drag_windows = state
        .windows()
        .into_iter()
        .filter(|window| window.active_drag().is_some());

      // Only one window should ever be actively dragged at a time, but
      // just in case, iterate over all active drag windows.
      for window in active_drag_windows {
        let new_rect = try_warn!(window.native().frame());

        window.update_native_properties(|properties| {
          properties.frame = new_rect;
        });

        handle_window_moved_or_resized_end(&window, state, config)?;
      }
    }

    return Ok(());
  }

  if let MouseEvent::Move {
    pressed_buttons,
    // LINT: `window_below_cursor` is only used on macOS.
    #[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
    window_below_cursor,
    position,
    ..
  } = event
  {
    // Ignore event if left/right-click is down. Otherwise, this causes
    // focus to jitter when a window is being resized by its drag
    // handles.
    if pressed_buttons.contains(&MouseButton::Left)
      || pressed_buttons.contains(&MouseButton::Right)
      || !config.value.general.focus_follows_cursor
    {
      return Ok(());
    }

    // On macOS, also ignore if the OS focused window isn't the same as the
    // WM's focused window. On Windows, this is commonly the case after
    // interacting with the desktop, a bar, or a widget. Instead,
    // `is_hover_focus_paused` determines what shouldn't lose focus.
    #[cfg(target_os = "macos")]
    if !state.is_focus_synced {
      return Ok(());
    }

    let window_under_cursor = {
      #[cfg(target_os = "macos")]
      {
        window_below_cursor.and_then(|window_id| {
          state
            .windows()
            .into_iter()
            .find(|w| w.native().id() == window_id)
        })
      }
      #[cfg(target_os = "windows")]
      {
        state
          .dispatcher
          .window_from_point(position)?
          .and_then(|native| state.window_from_native(&native))
      }
    };

    let foreground_window = try_warn!(state.dispatcher.focused_window());

    let focus_target = hover_focus_target(
      window_under_cursor,
      position,
      has_lost_native_focus(&foreground_window, state),
      state,
    )?;

    // Check for whether to pause last, since it's relatively expensive.
    if let Some(focus_target) = focus_target {
      if !is_hover_focus_paused(&foreground_window, state, config) {
        set_focused_descendant(&focus_target, None);
        state.pending_sync.queue_focus_change();
      }
    }
  }

  Ok(())
}

/// Gets the container that should receive focus because of the cursor
/// being over it.
///
/// Returns `None` if focus should be left as is.
fn hover_focus_target(
  window_under_cursor: Option<WindowContainer>,
  cursor_position: &Point,
  has_lost_native_focus: bool,
  state: &WmState,
) -> anyhow::Result<Option<Container>> {
  let focused_container =
    state.focused_container().context("No focused container.")?;

  // Focus whichever window is currently under the cursor. This includes
  // the window that already has the WM's focus if it lost native focus.
  if let Some(window) = window_under_cursor {
    let should_focus =
      focused_container.id() != window.id() || has_lost_native_focus;

    return Ok(should_focus.then(|| window.into()));
  }

  // Focus the monitor if no window is under the cursor.
  let cursor_monitor = state
    .monitor_at_point(cursor_position)
    .context("No monitor under cursor.")?;

  let focused_monitor = focused_container
    .monitor()
    .context("Focused container has no monitor.")?;

  // Avoid setting focus to the same monitor.
  if cursor_monitor.id() == focused_monitor.id() {
    return Ok(None);
  }

  Ok(cursor_monitor.displayed_workspace().map(Into::into))
}

/// Whether native focus has gone from the WM's focused window to a window
/// of a different application.
///
/// Popups that belong to the focused window (e.g. a browser's extension
/// popup) often take native focus and close once they lose it, so these
/// are not considered as a loss of focus.
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn has_lost_native_focus(
  foreground_window: &NativeWindow,
  state: &WmState,
) -> bool {
  #[cfg(target_os = "windows")]
  {
    !state.is_focus_synced
      && state
        .focused_container()
        .and_then(|focused| focused.as_window_container().ok())
        .is_some_and(|window| {
          window.native().process_id() != foreground_window.process_id()
        })
  }
  #[cfg(not(target_os = "windows"))]
  {
    false
  }
}

/// Whether the cursor shouldn't take focus from the window that currently
/// has native focus.
fn is_hover_focus_paused(
  foreground_window: &NativeWindow,
  state: &WmState,
  config: &UserConfig,
) -> bool {
  // There is temporarily no foreground window while focus is changing.
  #[cfg(target_os = "windows")]
  if foreground_window.id().0 == 0 {
    return false;
  }

  match NativeWindowProperties::try_from(foreground_window) {
    Ok(properties) => {
      is_fullscreen_app(&properties, state)
        || config.is_focus_follows_cursor_paused_by(&properties)
    }
    // Err on the side of caution for windows that can't be inspected (e.g.
    // system prompts running with higher privileges).
    Err(_) => true,
  }
}

/// Whether the window is a borderless window that covers a monitor, such
/// as a fullscreen game. These can minimize themselves on losing focus.
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn is_fullscreen_app(
  properties: &NativeWindowProperties,
  state: &WmState,
) -> bool {
  #[cfg(target_os = "windows")]
  {
    // The desktop is also a borderless window that covers the monitor.
    let is_desktop =
      matches!(properties.class_name.as_str(), "Progman" | "WorkerW");

    !is_desktop
      && !properties.is_resizable
      && state.monitors().iter().any(|monitor| {
        properties
          .frame
          .contains_rect(&monitor.native_properties().bounds)
      })
  }
  #[cfg(not(target_os = "windows"))]
  {
    false
  }
}

#[cfg(test)]
mod tests {
  use std::mem::ManuallyDrop;

  use wm_platform::{Point, Rect};

  use super::{hover_focus_target, is_fullscreen_app};
  use crate::{
    models::{Monitor, NativeWindowProperties, TilingWindow, Workspace},
    test_utils::{MOCK_MONITOR_HEIGHT, MOCK_MONITOR_WIDTH},
    traits::CommonGetters,
    wm_state::WmState,
  };

  const FIRST_MONITOR: Point = Point { x: 100, y: 100 };
  const SECOND_MONITOR: Point = Point {
    x: MOCK_MONITOR_WIDTH + 100,
    y: 100,
  };

  fn second_monitor_bounds() -> Rect {
    Rect::from_xy(
      MOCK_MONITOR_WIDTH,
      0,
      MOCK_MONITOR_WIDTH,
      MOCK_MONITOR_HEIGHT,
    )
  }

  /// Creates a state where the first monitor has windows `a` and `b`, and
  /// the second monitor is empty. Window `a` has focus.
  fn two_monitors() -> ManuallyDrop<WmState> {
    let windows = ["a", "b"].map(|title| {
      TilingWindow::mock().title(title.to_string()).call().into()
    });

    WmState::mock(vec![
      Monitor::mock()
        .workspaces(vec![Workspace::mock()
          .tiling_containers(windows.into())
          .call()])
        .call(),
      Monitor::mock()
        .bounds(second_monitor_bounds())
        .working_area(second_monitor_bounds())
        .workspaces(vec![Workspace::mock().name("2".to_string()).call()])
        .call(),
    ])
  }

  #[test]
  fn focuses_window_under_cursor() {
    let state = two_monitors();
    let window = state.window_by_title("b");

    for has_lost_native_focus in [false, true] {
      let target = hover_focus_target(
        Some(window.clone()),
        &FIRST_MONITOR,
        has_lost_native_focus,
        &state,
      );

      assert_eq!(target.unwrap(), Some(window.clone().into()));
    }
  }

  /// For example, after clicking on a bar and moving back to the window.
  #[test]
  fn refocuses_window_that_lost_native_focus() {
    let state = two_monitors();
    let window = state.window_by_title("a");
    assert_eq!(state.focused_container(), Some(window.clone().into()));

    let target = |has_lost_native_focus| {
      hover_focus_target(
        Some(window.clone()),
        &FIRST_MONITOR,
        has_lost_native_focus,
        &state,
      )
      .unwrap()
    };

    assert_eq!(target(false), None);
    assert_eq!(target(true), Some(window.clone().into()));
  }

  #[test]
  fn focuses_workspace_of_other_monitor() {
    let state = two_monitors();
    let workspace = state.workspace_by_name("2").unwrap();

    for has_lost_native_focus in [false, true] {
      let target = |position| {
        hover_focus_target(None, position, has_lost_native_focus, &state)
          .unwrap()
      };

      assert_eq!(target(&SECOND_MONITOR), Some(workspace.as_container()));
      assert_eq!(target(&FIRST_MONITOR), None);
    }
  }

  #[test]
  #[cfg(target_os = "windows")]
  fn detects_fullscreen_apps() {
    let state = two_monitors();

    let is_fullscreen = |frame: Rect, class_name: &str, is_resizable| {
      let properties = NativeWindowProperties::mock()
        .frame(frame)
        .class_name(class_name.to_string())
        .is_resizable(is_resizable)
        .call();

      is_fullscreen_app(&properties, &state)
    };

    let bounds = second_monitor_bounds();
    assert!(is_fullscreen(bounds.clone(), "Game", false));

    // Windows with a sizing border, the desktop, and widgets.
    assert!(!is_fullscreen(bounds.clone(), "Chrome", true));
    assert!(!is_fullscreen(bounds.clone(), "Progman", false));
    assert!(!is_fullscreen(bounds.clone(), "WorkerW", false));
    assert!(!is_fullscreen(bounds.inset(20), "Widget", false));
  }
}
