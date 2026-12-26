use anyhow::Context;
use tracing::info;

use crate::{
  commands::{
    container::{
      move_container_within_tree, restore_dwindle_layout,
      set_focused_descendant, tiling_insertion_target,
    },
    workspace::activate_workspace,
  },
  models::{WindowContainer, WorkspaceTarget},
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub fn move_window_to_workspace(
  window: WindowContainer,
  target: WorkspaceTarget,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let current_workspace = window.workspace().context("No workspace.")?;
  let current_monitor =
    current_workspace.monitor().context("No monitor.")?;

  let (target_workspace_name, target_workspace) =
    state.workspace_by_target(&current_workspace, target, config)?;

  // Retrieve or activate the target workspace by its name.
  let target_workspace = match target_workspace {
    Some(_) => anyhow::Ok(target_workspace),
    _ => match target_workspace_name {
      Some(name) => {
        activate_workspace(Some(&name), None, state, config)?;

        Ok(state.workspace_by_name(&name))
      }
      _ => Ok(None),
    },
  }?;

  if let Some(target_workspace) = target_workspace {
    if target_workspace.id() == current_workspace.id() {
      return Ok(());
    }

    info!(
      "Moving window to workspace: '{}'.",
      target_workspace.config().name
    );

    let target_monitor =
      target_workspace.monitor().context("No monitor.")?;

    // Since target workspace could be on a different monitor, adjustments
    // might need to be made because of DPI.
    if current_monitor
      .has_dpi_difference(&target_monitor.clone().into())?
    {
      window.set_has_pending_dpi_adjustment(true);
    }

    // Update floating placement if the window has to cross monitors.
    if target_monitor.id() != current_monitor.id() {
      window.set_floating_placement(
        window
          .floating_placement()
          .translate_to_center(&target_workspace.to_rect()?),
      );
    }

    if let WindowContainer::NonTilingWindow(window) = &window {
      window.set_insertion_target(None);
    }

    // Focus target is `None` if the window is not focused.
    let focus_target = state.focus_target_after_removal(&window);

    let focus_reset_target = if target_workspace.is_displayed() {
      None
    } else {
      target_monitor.descendant_focus_order().next()
    };

    // Insert the window into the target workspace.
    let (target_parent, target_index) = if window.is_tiling_window() {
      tiling_insertion_target(&target_workspace, config)?
    } else {
      (
        target_workspace.clone().into(),
        target_workspace.child_count(),
      )
    };

    move_container_within_tree(
      &window.clone().into(),
      &target_parent,
      target_index,
      state,
    )?;

    restore_dwindle_layout(&current_workspace, config)?;

    // When moving a focused window within the tree to another workspace,
    // the target workspace will get displayed. If moving the window e.g.
    // from monitor 1 -> 2, and the target workspace is hidden on that
    // monitor, we want to reset focus to the workspace that was displayed
    // on that monitor.
    if let Some(focus_reset_target) = focus_reset_target {
      set_focused_descendant(
        &focus_reset_target,
        Some(&target_monitor.into()),
      );
    }

    // Retain focus within the workspace from where the window was moved.
    if let Some(focus_target) = focus_target {
      set_focused_descendant(&focus_target, None);
      state.pending_sync.queue_focus_change();
    }

    match window {
      WindowContainer::NonTilingWindow(_) => {
        state.pending_sync.queue_container_to_redraw(window);
      }
      WindowContainer::TilingWindow(_) => {
        state
          .pending_sync
          .queue_containers_to_redraw(current_workspace.tiling_children())
          .queue_containers_to_redraw(target_workspace.tiling_children());
      }
    }

    state
      .pending_sync
      .queue_workspace_to_reorder(target_workspace);
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use std::mem::ManuallyDrop;

  use wm_common::TilingDirection;
  use wm_platform::Rect;

  use super::move_window_to_workspace;
  use crate::{
    models::{
      Monitor, SplitContainer, TilingWindow, Workspace, WorkspaceTarget,
    },
    test_utils::{MOCK_MONITOR_HEIGHT, MOCK_MONITOR_WIDTH},
    user_config::UserConfig,
    wm_state::WmState,
  };

  /// Creates a state with the layouts `H[a V[b c]]` and `H[d e]` on two
  /// adjacent monitors.
  fn two_monitors() -> ManuallyDrop<WmState> {
    let window =
      |title: &str| TilingWindow::mock().title(title.to_string()).call();

    let monitor = |name: &str, x, tiling_containers| {
      let bounds =
        Rect::from_xy(x, 0, MOCK_MONITOR_WIDTH, MOCK_MONITOR_HEIGHT);

      Monitor::mock()
        .bounds(bounds.clone())
        .working_area(bounds)
        .workspaces(vec![Workspace::mock()
          .name(name.to_string())
          .tiling_containers(tiling_containers)
          .call()])
        .call()
    };

    let split = SplitContainer::mock()
      .tiling_direction(TilingDirection::Vertical)
      .tiling_containers(vec![window("b").into(), window("c").into()])
      .call();

    WmState::mock(vec![
      monitor("1", 0, vec![window("a").into(), split.into()]),
      monitor(
        "2",
        MOCK_MONITOR_WIDTH,
        vec![window("d").into(), window("e").into()],
      ),
    ])
  }

  fn move_to_second_workspace(
    title: &str,
    state: &mut WmState,
    config: &UserConfig,
  ) {
    move_window_to_workspace(
      state.window_by_title(title),
      WorkspaceTarget::Name("2".to_string()),
      state,
      config,
    )
    .unwrap();
  }

  #[test]
  fn default_layout_shares_parent() {
    let mut state = two_monitors();
    let config = UserConfig::mock("{}");

    move_to_second_workspace("a", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "V[b c]");
    assert_eq!(state.workspace_layout("2"), "H[d a e]");

    move_to_second_workspace("b", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "V[c]");
  }

  #[test]
  fn dwindle_splits_window_in_target_workspace() {
    let mut state = two_monitors();
    let config =
      UserConfig::mock("window_behavior: { tiling_layout: 'dwindle' }");

    move_to_second_workspace("a", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "V[b c]");
    assert_eq!(state.workspace_layout("2"), "H[V[d a] e]");

    // The original workspace goes back to the monitor's orientation.
    move_to_second_workspace("b", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "H[c]");

    move_to_second_workspace("c", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "H[]");
  }

  #[test]
  fn dwindle_removes_redundant_split() {
    let mut state = two_monitors();
    let config =
      UserConfig::mock("window_behavior: { tiling_layout: 'dwindle' }");

    move_to_second_workspace("c", &mut state, &config);
    assert_eq!(state.workspace_layout("1"), "H[a b]");
  }
}
