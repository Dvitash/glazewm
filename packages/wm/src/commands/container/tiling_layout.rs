use anyhow::Context;
use wm_common::TilingDirection;

use super::{flatten_split_container, wrap_in_split_container};
use crate::{
  models::{Container, SplitContainer, TilingContainer, Workspace},
  traits::{CommonGetters, PositionGetters, TilingDirectionGetters},
  user_config::UserConfig,
};

/// Gets where to insert a tiling window within a workspace.
///
/// The window goes after the last focused tiling window, or at the end of
/// the workspace if there isn't one.
///
/// With `TilingLayout::Dwindle`, this also prepares the tree so that the
/// last focused tiling window gets split in half along its longer side.
///
/// Returns tuple of (parent container, insertion index).
pub fn tiling_insertion_target(
  workspace: &Workspace,
  config: &UserConfig,
) -> anyhow::Result<(Container, usize)> {
  let sibling = workspace
    .descendant_focus_order()
    .find_map(|descendant| descendant.as_tiling_window().cloned());

  let Some(sibling) = sibling else {
    if config.is_dwindle_layout() {
      reset_tiling_direction(workspace)?;
    }

    return Ok((workspace.clone().into(), workspace.child_count()));
  };

  if config.is_dwindle_layout() {
    let parent = sibling
      .direction_container()
      .context("No direction container.")?;

    let tiling_direction =
      TilingDirection::from_longer_side(&sibling.to_rect()?);

    if sibling.tiling_siblings().next().is_none() {
      parent.set_tiling_direction(tiling_direction);
    } else {
      wrap_in_split_container(
        &SplitContainer::new(tiling_direction, config.value.gaps.clone()),
        &parent.into(),
        &[sibling.clone().into()],
      )?;
    }
  }

  Ok((sibling.parent().context("No parent.")?, sibling.index() + 1))
}

/// Tidies up a workspace after a window has been removed from it.
///
/// Removes split containers that no longer split anything. If there's at
/// most one tiling window left, the workspace goes back to splitting along
/// the longer side of its monitor.
///
/// No-op unless `TilingLayout::Dwindle` is used.
pub fn restore_dwindle_layout(
  workspace: &Workspace,
  config: &UserConfig,
) -> anyhow::Result<()> {
  if !config.is_dwindle_layout() {
    return Ok(());
  }

  let redundant_splits = workspace
    .descendants()
    .filter_map(|descendant| descendant.as_split().cloned())
    .filter(|split| split.child_count() <= 1)
    .collect::<Vec<_>>();

  for split in redundant_splits {
    flatten_split_container(split)?;
  }

  let tiling_children = workspace.tiling_children().collect::<Vec<_>>();

  match tiling_children.as_slice() {
    // The workspace can take over from a split that fills it.
    [TilingContainer::Split(split)] => {
      let tiling_direction = split.tiling_direction();
      flatten_split_container(split.clone())?;
      workspace.set_tiling_direction(tiling_direction);
      Ok(())
    }
    [] | [_] => reset_tiling_direction(workspace),
    _ => Ok(()),
  }
}

/// Sets a workspace to split along the longer side of its monitor.
fn reset_tiling_direction(workspace: &Workspace) -> anyhow::Result<()> {
  let monitor = workspace.monitor().context("No monitor.")?;

  workspace.set_tiling_direction(TilingDirection::from_longer_side(
    &monitor.to_rect()?,
  ));

  Ok(())
}

#[cfg(test)]
mod tests {
  use wm_platform::Rect;

  use super::{restore_dwindle_layout, tiling_insertion_target};
  use crate::{
    commands::container::{
      attach_container, detach_container, set_focused_descendant,
    },
    models::{Monitor, TilingWindow, Workspace},
    test_utils::layout,
    traits::{CommonGetters, PositionGetters, TilingSizeGetters},
    user_config::UserConfig,
  };

  const DWINDLE: &str = "window_behavior: { tiling_layout: 'dwindle' }";

  /// Creates a workspace on a monitor of the given size, and opens a
  /// window for each of the titles.
  fn open_windows(
    config: &UserConfig,
    (width, height): (i32, i32),
    titles: &[&str],
  ) -> (Monitor, Workspace, Vec<TilingWindow>) {
    let bounds = Rect::from_xy(0, 0, width, height);
    let workspace = Workspace::mock().call();
    let monitor = Monitor::mock()
      .bounds(bounds.clone())
      .working_area(bounds)
      .workspaces(vec![workspace.clone()])
      .call();

    let windows = titles
      .iter()
      .map(|title| open_window(config, &workspace, title))
      .collect();

    (monitor, workspace, windows)
  }

  fn open_window(
    config: &UserConfig,
    workspace: &Workspace,
    title: &str,
  ) -> TilingWindow {
    let window = TilingWindow::mock().title(title.to_string()).call();
    let (parent, index) =
      tiling_insertion_target(workspace, config).unwrap();

    attach_container(&window.clone().into(), &parent, Some(index))
      .unwrap();
    set_focused_descendant(&window.clone().into(), None);
    window
  }

  fn size(window: &TilingWindow) -> (i32, i32) {
    let rect = window.to_rect().unwrap();
    (rect.width(), rect.height())
  }

  #[test]
  fn default_layout_shares_parent() {
    let config = UserConfig::mock("{}");
    let (_monitor, workspace, _) =
      open_windows(&config, (1600, 800), &["a", "b", "c"]);

    assert_eq!(layout(&workspace.into()), "H[a b c]");
  }

  #[test]
  fn dwindle_splits_longer_side() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, windows) =
      open_windows(&config, (1600, 1000), &["a", "b", "c", "d"]);

    assert_eq!(layout(&workspace.into()), "H[a V[b H[c d]]]");
    assert_eq!(size(&windows[0]), (800, 1000));
    assert_eq!(size(&windows[1]), (800, 500));
    assert_eq!(size(&windows[2]), (400, 500));
    assert_eq!(size(&windows[3]), (400, 500));
  }

  #[test]
  fn dwindle_splits_last_focused_window() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, windows) =
      open_windows(&config, (1600, 1000), &["a", "b"]);

    set_focused_descendant(&windows[0].clone().into(), None);
    open_window(&config, &workspace, "c");

    assert_eq!(layout(&workspace.into()), "H[V[a c] b]");
  }

  #[test]
  fn dwindle_uses_orientation_of_portrait_monitor() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, _) =
      open_windows(&config, (1000, 1600), &["a", "b", "c"]);

    assert_eq!(layout(&workspace.into()), "V[a H[b c]]");
  }

  /// On an ultrawide, half of the monitor is still wider than it's tall.
  #[test]
  fn dwindle_halves_window_with_same_direction_as_parent() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, windows) =
      open_windows(&config, (4000, 1000), &["a", "b", "c"]);

    assert_eq!(layout(&workspace.clone().into()), "H[a H[b c]]");
    assert_eq!(size(&windows[0]), (2000, 1000));
    assert_eq!(size(&windows[1]), (1000, 1000));
    assert_eq!(size(&windows[2]), (1000, 1000));

    detach_container(windows[0].clone().into()).unwrap();
    restore_dwindle_layout(&workspace, &config).unwrap();
    assert_eq!(layout(&workspace.into()), "H[b c]");
    assert_eq!(size(&windows[1]), (2000, 1000));
  }

  #[test]
  fn restores_layout_after_removal() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, windows) =
      open_windows(&config, (1600, 1000), &["a", "b", "c", "d"]);

    let close = |window: &TilingWindow| {
      detach_container(window.clone().into()).unwrap();
      restore_dwindle_layout(&workspace, &config).unwrap();
      layout(&workspace.clone().into())
    };

    assert_eq!(close(&windows[1]), "H[a H[c d]]");
    assert_eq!(close(&windows[3]), "H[a c]");
    assert!((windows[2].tiling_size() - 0.5).abs() < f32::EPSILON);
    assert_eq!(close(&windows[0]), "H[c]");
    assert_eq!(close(&windows[2]), "H[]");
  }

  /// The workspace takes the direction of a split that fills it, which
  /// shouldn't persist once a single window is left.
  #[test]
  fn resets_tiling_direction_of_single_window() {
    let config = UserConfig::mock(DWINDLE);
    let (_monitor, workspace, windows) =
      open_windows(&config, (1600, 1000), &["a", "b", "c"]);

    detach_container(windows[0].clone().into()).unwrap();
    restore_dwindle_layout(&workspace, &config).unwrap();
    assert_eq!(layout(&workspace.clone().into()), "V[b c]");

    detach_container(windows[1].clone().into()).unwrap();
    restore_dwindle_layout(&workspace, &config).unwrap();
    assert_eq!(layout(&workspace.clone().into()), "H[c]");
    assert_eq!(workspace.child_count(), 1);
  }
}
