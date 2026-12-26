use anyhow::Context;
use wm_common::{WindowState, WmEvent};

use crate::{
  commands::container::{
    detach_container, flatten_child_split_containers,
    restore_dwindle_layout, set_focused_descendant,
  },
  models::WindowContainer,
  traits::{CommonGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

#[allow(clippy::needless_pass_by_value)]
pub fn unmanage_window(
  window: WindowContainer,
  state: &mut WmState,
  config: &UserConfig,
) -> anyhow::Result<()> {
  #[cfg(target_os = "windows")]
  state.cancel_browser_start(&window);

  let workspace = window.workspace().context("No workspace.")?;

  // Create iterator of parent, grandparent, and great-grandparent.
  let ancestors = window.ancestors().take(3).collect::<Vec<_>>();

  // Get container to switch focus to after the window has been removed.
  let focus_target = state.focus_target_after_removal(&window.clone());

  detach_container(window.clone().into())?;

  // After detaching the container, flatten any redundant split containers.
  // For example, in the layout V[1 H[2]] where container 1 is detached to
  // become V[H[2]], this will then need to be flattened to V[2].
  for ancestor in ancestors.iter().rev() {
    flatten_child_split_containers(ancestor)?;
  }

  restore_dwindle_layout(&workspace, config)?;

  state.emit_event(WmEvent::WindowUnmanaged {
    unmanaged_id: window.id(),
    #[allow(clippy::cast_possible_wrap, clippy::unnecessary_cast)]
    unmanaged_handle: window.native().id().0 as isize,
  });

  // Reassign focus to suitable target.
  if let Some(focus_target) = focus_target {
    set_focused_descendant(&focus_target, None);
    state.pending_sync.queue_focus_change();
    state.unmanaged_or_minimized_timestamp =
      Some(std::time::Instant::now());
  }

  // Sibling containers need to be redrawn if the window was tiling.
  if window.state() == WindowState::Tiling {
    let ancestor_to_redraw = ancestors
      .into_iter()
      .chain(std::iter::once(workspace.into()))
      .find(|ancestor| !ancestor.is_detached())
      .context("No ancestor to redraw.")?;

    state
      .pending_sync
      .queue_containers_to_redraw(ancestor_to_redraw.tiling_children());
  }

  Ok(())
}

#[cfg(test)]
mod tests {
  use wm_common::TilingDirection;

  use super::unmanage_window;
  use crate::{
    models::{Monitor, SplitContainer, TilingWindow, Workspace},
    user_config::UserConfig,
    wm_state::WmState,
  };

  /// Closes windows in the layout `H[a V[b c]]`. Returns the resulting
  /// layout.
  fn layout_after_closing(titles: &[&str], config: &str) -> String {
    layout_with_split_after_closing(
      TilingDirection::Vertical,
      titles,
      config,
    )
  }

  /// Closes windows in the layout `H[a split[b c]]`. Returns the resulting
  /// layout.
  fn layout_with_split_after_closing(
    split_direction: TilingDirection,
    titles: &[&str],
    config: &str,
  ) -> String {
    let window =
      |title: &str| TilingWindow::mock().title(title.to_string()).call();

    let split = SplitContainer::mock()
      .tiling_direction(split_direction)
      .tiling_containers(vec![window("b").into(), window("c").into()])
      .call();

    let workspace = Workspace::mock()
      .tiling_containers(vec![window("a").into(), split.into()])
      .call();

    let mut state = WmState::mock(vec![Monitor::mock()
      .workspaces(vec![workspace])
      .call()]);

    let config = UserConfig::mock(config);

    for title in titles {
      let window = state.window_by_title(title);
      unmanage_window(window, &mut state, &config).unwrap();
    }

    state.workspace_layout("1")
  }

  #[test]
  fn default_layout_keeps_direction_of_flattened_split() {
    assert_eq!(layout_after_closing(&["a"], "{}"), "V[b c]");
    assert_eq!(layout_after_closing(&["a", "b"], "{}"), "V[c]");
    assert_eq!(layout_after_closing(&["c"], "{}"), "H[a V[b]]");
  }

  #[test]
  fn dwindle_resets_tiling_direction() {
    let config = "window_behavior: { tiling_layout: 'dwindle' }";
    assert_eq!(layout_after_closing(&["a"], config), "V[b c]");
    assert_eq!(layout_after_closing(&["a", "b"], config), "H[c]");
    assert_eq!(layout_after_closing(&["c"], config), "H[a b]");
    assert_eq!(layout_after_closing(&["a", "b", "c"], config), "H[]");
  }

  /// The dwindle layout can have a split with the same direction as its
  /// parent on ultrawide monitors.
  #[test]
  fn keeps_direction_of_split_that_matches_parent() {
    let layout = layout_with_split_after_closing(
      TilingDirection::Horizontal,
      &["a"],
      "window_behavior: { tiling_layout: 'dwindle' }",
    );

    assert_eq!(layout, "H[b c]");
  }
}
