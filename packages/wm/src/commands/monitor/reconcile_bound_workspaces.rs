use anyhow::Context;
use wm_common::WmEvent;

use crate::{
  commands::{
    container::{move_container_within_tree, set_focused_descendant},
    workspace::{
      activate_workspace, deactivate_workspace, sort_workspaces,
    },
  },
  models::{Monitor, Workspace},
  traits::CommonGetters,
  user_config::UserConfig,
  wm_state::WmState,
};

/// Moves every workspace with a `bind_to_monitor` config to the monitor
/// that it's bound to.
///
/// Any change in displays can shift the index of existing monitors, so all
/// workspaces are considered rather than only those for a new monitor.
/// Workspaces stay where they are if their monitor isn't connected.
///
/// Focus is retained, and each monitor displays whichever of its
/// workspaces was displayed or focused most recently.
///
/// NOTE: Monitors need to be sorted beforehand.
pub fn reconcile_bound_workspaces(
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let focused_container = state.focused_container();

  // Get workspaces and their original monitor by how recently they had
  // focus. Displayed workspaces always come before hidden ones.
  let mut original_workspaces = state
    .workspaces()
    .into_iter()
    .map(|workspace| {
      let monitor = workspace.monitor().context("No monitor.")?;
      anyhow::Ok((workspace, monitor))
    })
    .try_collect::<Vec<_>>()?;

  original_workspaces.sort_by_key(|(workspace, monitor)| {
    (workspace.focus_index(), monitor.focus_index())
  });

  // Move all workspaces before activating any new ones. A monitor can be
  // left without workspaces until its own bound workspaces are moved to
  // it.
  for (workspace, monitor) in &original_workspaces {
    let bound_monitor = state
      .monitors()
      .into_iter()
      .find(|monitor| is_bound_to(workspace, monitor));

    if let Some(bound_monitor) = bound_monitor {
      if bound_monitor.id() != monitor.id() {
        move_to_monitor(workspace, &bound_monitor, state)?;
      }
    }
  }

  for monitor in state.monitors() {
    activate_missing_workspaces(
      &monitor,
      &original_workspaces,
      state,
      config,
    )?;
  }

  // Moving a workspace can affect which workspace is displayed, so restore
  // the original focus order within each monitor.
  for (workspace, _) in original_workspaces.iter().rev() {
    let workspace = workspace.as_container();
    set_focused_descendant(&workspace, Some(&workspace));
  }

  if let Some(focused_container) = focused_container {
    set_focused_descendant(&focused_container, None);
  }

  for workspace in state.workspaces() {
    if !workspace.config().keep_alive
      && !workspace.has_children()
      && !workspace.is_displayed()
    {
      deactivate_workspace(workspace, state)?;
    }
  }

  for monitor in state.monitors() {
    sort_workspaces(&monitor, config)?;
  }

  for (workspace, original_monitor) in original_workspaces {
    let has_moved = workspace
      .monitor()
      .is_some_and(|monitor| monitor.id() != original_monitor.id());

    if has_moved {
      tracing::info!("Workspace moved to its bound monitor: {workspace}");

      state.emit_event(WmEvent::WorkspaceUpdated {
        updated_workspace: workspace.to_dto()?,
      });
    }
  }

  Ok(())
}

/// Activates the `keep_alive` workspaces that are bound to a monitor, and
/// ensures that the monitor has at least one workspace.
fn activate_missing_workspaces(
  monitor: &Monitor,
  original_workspaces: &[(Workspace, Monitor)],
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  let keep_alive_configs = config
    .inactive_workspace_configs(&state.workspaces())
    .into_iter()
    .filter(|config| {
      config.keep_alive
        && config
          .bind_to_monitor
          .is_some_and(|index| monitor.index() == index as usize)
    })
    .collect::<Vec<_>>();

  for workspace_config in keep_alive_configs {
    activate_workspace(
      Some(&workspace_config.name),
      Some(monitor.clone()),
      state,
      config,
    )?;
  }

  if monitor.child_count() > 0 {
    return Ok(());
  }

  // If all workspaces are already in use, then take one from a monitor
  // that has several. Prefer one that was originally on this monitor.
  if config
    .inactive_workspace_configs(&state.workspaces())
    .is_empty()
  {
    let spare_workspace = original_workspaces
      .iter()
      .filter(|(workspace, _)| {
        workspace
          .monitor()
          .is_some_and(|monitor| monitor.child_count() > 1)
      })
      .min_by_key(|(_, original_monitor)| {
        original_monitor.id() != monitor.id()
      });

    if let Some((workspace, _)) = spare_workspace {
      return move_to_monitor(workspace, monitor, state);
    }
  }

  activate_workspace(None, Some(monitor.clone()), state, config)
}

/// Whether the workspace has a `bind_to_monitor` config that matches the
/// monitor.
fn is_bound_to(workspace: &Workspace, monitor: &Monitor) -> bool {
  workspace
    .config()
    .bind_to_monitor
    .is_some_and(|index| monitor.index() == index as usize)
}

/// Moves a workspace to a monitor without queueing any redraws.
fn move_to_monitor(
  workspace: &Workspace,
  monitor: &Monitor,
  state: &WmState,
) -> anyhow::Result<()> {
  move_container_within_tree(
    &workspace.clone().into(),
    &monitor.clone().into(),
    monitor.child_count(),
    state,
  )
}

#[cfg(test)]
mod tests {
  use wm_platform::Rect;

  use super::reconcile_bound_workspaces;
  use crate::{
    commands::{
      container::set_focused_descendant, monitor::sort_monitors,
    },
    models::{Monitor, TilingWindow, Workspace},
    test_utils::{MOCK_MONITOR_HEIGHT, MOCK_MONITOR_WIDTH},
    traits::CommonGetters,
    user_config::UserConfig,
    wm_state::WmState,
  };

  /// Workspaces 1 and 2 are bound to the left monitor, and 3 and 4 to the
  /// right monitor.
  const CONFIG: &str = "
    workspaces:
      - { name: '1', bind_to_monitor: 0 }
      - { name: '2', bind_to_monitor: 0 }
      - { name: '3', bind_to_monitor: 1 }
      - { name: '4', bind_to_monitor: 1 }
      - { name: '5' }
  ";

  /// Creates a workspace with a single window.
  fn workspace(name: &str, bind_to_monitor: Option<u32>) -> Workspace {
    Workspace::mock()
      .name(name.to_string())
      .maybe_bind_to_monitor(bind_to_monitor)
      .tiling_containers(vec![TilingWindow::mock()
        .title(format!("window_{name}"))
        .call()
        .into()])
      .call()
  }

  /// Creates a monitor at the given position from left-to-right. The first
  /// workspace is displayed.
  fn monitor(position: i32, workspaces: Vec<Workspace>) -> Monitor {
    let bounds = Rect::from_xy(
      position * MOCK_MONITOR_WIDTH,
      0,
      MOCK_MONITOR_WIDTH,
      MOCK_MONITOR_HEIGHT,
    );

    Monitor::mock()
      .bounds(bounds.clone())
      .working_area(bounds)
      .workspaces(workspaces)
      .call()
  }

  fn reconcile(state: &mut WmState, config: &str) -> Vec<Vec<String>> {
    sort_monitors(&state.root_container).unwrap();
    reconcile_bound_workspaces(state, &UserConfig::mock(config)).unwrap();
    state.workspace_names()
  }

  #[test]
  fn swaps_workspaces_when_monitors_wake_in_reverse_order() {
    let mut state = WmState::mock(vec![
      monitor(1, vec![workspace("1", Some(0)), workspace("2", Some(0))]),
      monitor(0, vec![workspace("4", Some(1)), workspace("3", Some(1))]),
    ]);

    let focused = state.focused_container();
    assert_eq!(reconcile(&mut state, CONFIG), [["1*", "2"], ["3", "4*"]]);
    assert_eq!(state.focused_container(), focused);
  }

  #[test]
  fn swaps_workspaces_when_none_are_inactive() {
    let mut state = WmState::mock(vec![
      monitor(0, vec![workspace("2", Some(1))]),
      monitor(1, vec![workspace("1", Some(0))]),
    ]);

    let config = "
      workspaces:
        - { name: '1', bind_to_monitor: 0 }
        - { name: '2', bind_to_monitor: 1 }
    ";

    let focused = state.focused_container();
    assert_eq!(reconcile(&mut state, config), [["1*"], ["2*"]]);
    assert_eq!(state.focused_container(), focused);
  }

  #[test]
  fn keeps_correctly_placed_workspaces() {
    let mut state = WmState::mock(vec![
      monitor(0, vec![workspace("2", Some(0)), workspace("1", Some(0))]),
      monitor(1, vec![workspace("5", None), workspace("3", Some(1))]),
    ]);

    let expected = [["1", "2*"], ["3", "5*"]];
    assert_eq!(reconcile(&mut state, CONFIG), expected);
    assert_eq!(reconcile(&mut state, CONFIG), expected);
  }

  #[test]
  fn returns_workspaces_to_reconnected_monitor() {
    // The monitor displayed workspace 4 before it was disconnected.
    let mut state = WmState::mock(vec![
      monitor(
        0,
        vec![
          workspace("1", Some(0)),
          workspace("4", Some(1)),
          workspace("3", Some(1)),
        ],
      ),
      monitor(1, vec![]),
    ]);

    assert_eq!(
      reconcile(&mut state, CONFIG),
      [vec!["1*"], vec!["3", "4*"]]
    );
  }

  #[test]
  fn keeps_workspaces_of_disconnected_monitor() {
    let mut state = WmState::mock(vec![monitor(
      0,
      vec![workspace("3", Some(1)), workspace("1", Some(0))],
    )]);

    assert_eq!(reconcile(&mut state, CONFIG), [["1", "3*"]]);
  }

  #[test]
  fn activates_missing_workspaces() {
    let mut state = WmState::mock(vec![
      monitor(0, vec![workspace("3", Some(1))]),
      monitor(1, vec![]),
      monitor(2, vec![]),
    ]);

    let config = "
      workspaces:
        - { name: '1', bind_to_monitor: 0 }
        - { name: '3', bind_to_monitor: 1 }
        - { name: '4', bind_to_monitor: 1, keep_alive: true }
        - { name: '5' }
    ";

    assert_eq!(
      reconcile(&mut state, config),
      [vec!["1*"], vec!["3*", "4"], vec!["5*"]]
    );
  }

  /// A monitor can't be left without a workspace.
  #[test]
  fn keeps_workspace_if_monitor_would_be_empty() {
    let mut state = WmState::mock(vec![
      monitor(0, vec![workspace("1", Some(0))]),
      monitor(1, vec![workspace("2", Some(0))]),
    ]);

    let config = "
      workspaces:
        - { name: '1', bind_to_monitor: 0 }
        - { name: '2', bind_to_monitor: 0 }
    ";

    assert_eq!(reconcile(&mut state, config), [["1*"], ["2*"]]);
  }

  #[test]
  fn removes_hidden_empty_workspaces() {
    let mut state = WmState::mock(vec![
      monitor(0, vec![Workspace::mock().name("5".to_string()).call()]),
      monitor(1, vec![workspace("3", Some(1)), workspace("1", Some(0))]),
    ]);

    // Workspace 1 was hidden, so the empty workspace stays displayed.
    assert_eq!(
      reconcile(&mut state, CONFIG),
      [vec!["1", "5*"], vec!["3*"]]
    );

    let workspace = state.workspace_by_name("1").unwrap();
    set_focused_descendant(&workspace.as_container(), None);
    assert_eq!(reconcile(&mut state, CONFIG), [["1*"], ["3*"]]);
  }
}
