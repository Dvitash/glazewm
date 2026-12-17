//! Zen restores its saved bounds after the first layout. Reserve its tile
//! immediately, but reveal it only after the restored window fits.

use std::time::Duration;

use tokio::time::Instant;
use wm_common::{HideMethod, WindowState};
use wm_platform::{NativeWindowWindowsExt, OpacityValue, Rect};

use crate::{
  commands::general::platform_sync,
  models::WindowContainer,
  traits::{CommonGetters, PositionGetters, WindowGetters},
  user_config::UserConfig,
  wm_state::WmState,
};

pub struct BrowserStart {
  saved: Rect,
  saw_tile: bool,
  placing: bool,
  deadline: Instant,
}

fn matches(a: &Rect, b: &Rect) -> bool {
  a.left.abs_diff(b.left) <= 2
    && a.top.abs_diff(b.top) <= 2
    && a.right.abs_diff(b.right) <= 2
    && a.bottom.abs_diff(b.bottom) <= 2
}

fn tile(window: &WindowContainer) -> anyhow::Result<Rect> {
  Ok(window.to_rect()?.apply_delta(&window.border_delta(), None))
}

impl WmState {
  pub fn begin_browser_start(
    &mut self,
    window: &WindowContainer,
    config: &UserConfig,
  ) {
    if self.is_paused
      || config.value.general.hide_method != HideMethod::Cloak
      || window.state() != WindowState::Tiling
    {
      return;
    }
    let props = window.native_properties();
    if props.class_name != "MozillaWindowClass"
      || !props.process_name.eq_ignore_ascii_case("zen")
      || props.is_maximized
      || window.native().has_owner_window()
      || !tile(window).is_ok_and(|target| !matches(&props.frame, &target))
    {
      return;
    }
    let pid = window.native().process_id();
    if pid == 0
      || self.windows().iter().any(|other| {
        other.id() != window.id()
          && other.native().process_id() == pid
          && other.native_properties().class_name == "MozillaWindowClass"
      })
    {
      return;
    }

    // Cloak only until the first layout. A window left shell-cloaked
    // during session restore makes Zen open a second browser window.
    let _ = window.native().set_cloaked(true);
    if let Err(err) = window
      .native()
      .set_transparency(&OpacityValue::from_alpha(0))
    {
      tracing::warn!("Could not hide Zen during restore: {err}");
    }
    self.browser_starts.insert(
      window.id(),
      BrowserStart {
        saved: props.frame,
        saw_tile: false,
        placing: false,
        deadline: Instant::now() + Duration::from_millis(1900),
      },
    );
  }

  /// Return true while a location event belongs to startup, so a transient
  /// frame spanning two screens isn't mistaken for a fullscreen request.
  pub fn browser_moved(
    &mut self,
    window: &WindowContainer,
    frame: &Rect,
  ) -> anyhow::Result<bool> {
    let Some(start) = self.browser_starts.get_mut(&window.id()) else {
      return Ok(false);
    };
    if window.state() != WindowState::Tiling {
      self.cancel_browser_start(window);
      return Ok(false);
    }
    if matches(frame, &tile(window)?) {
      if start.placing {
        self.cancel_browser_start(window);
      } else {
        start.saw_tile = true;
      }
    } else if start.saw_tile
      && !start.placing
      && matches(frame, &start.saved)
    {
      start.placing = true;
      start.deadline = Instant::now() + Duration::from_millis(750);
      self.pending_sync.queue_container_to_redraw(window.clone());
    }
    Ok(true)
  }

  pub fn cancel_browser_start(&mut self, window: &WindowContainer) {
    if self.browser_starts.remove(&window.id()).is_some() {
      if let Err(err) = window
        .native()
        .set_transparency(&OpacityValue::from_alpha(u8::MAX))
      {
        tracing::warn!("Could not reveal Zen: {err}");
      }
    }
  }

  pub fn browser_deadline(&self) -> Option<Instant> {
    self.browser_starts.values().map(|s| s.deadline).min()
  }

  // Session restore may be disabled, clamped to another display, or emit
  // no final event. Never leave a window hidden waiting for an event.
  pub fn finish_browser_starts(
    &mut self,
    config: &UserConfig,
  ) -> anyhow::Result<()> {
    let now = Instant::now();
    for window in self.windows() {
      let Some(start) = self.browser_starts.get_mut(&window.id()) else {
        continue;
      };
      if start.deadline > now {
        continue;
      }
      if !self.is_paused
        && !start.placing
        && window.state() == WindowState::Tiling
        && window.native().frame().is_ok_and(|frame| {
          tile(&window).is_ok_and(|target| !matches(&frame, &target))
        })
      {
        start.placing = true;
        start.deadline = now + Duration::from_millis(750);
        self.pending_sync.queue_container_to_redraw(window);
      } else {
        self.cancel_browser_start(&window);
      }
    }
    if !self.is_paused && self.pending_sync.has_changes() {
      platform_sync(self, config)?;
    }
    Ok(())
  }
}

pub async fn wait(deadline: Option<Instant>) {
  match deadline {
    Some(at) => tokio::time::sleep_until(at).await,
    None => std::future::pending().await,
  }
}
