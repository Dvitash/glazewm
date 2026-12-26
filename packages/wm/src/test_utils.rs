//! Test utilities for creating mock container instances.
//!
//! This module provides default values and helper functions used by the
//! mock builders in the model modules.

use std::mem::ManuallyDrop;

use bon::bon;
use tokio::sync::mpsc;
use wm_common::{
  FloatingStateConfig, GapsConfig, TilingDirection, WindowState,
  WorkspaceConfig,
};
use wm_platform::{Dispatcher, Display, NativeWindow, Rect, RectDelta};

use crate::{
  commands::container::attach_container,
  models::{
    Container, Monitor, NativeMonitorProperties, NativeWindowProperties,
    NonTilingWindow, SplitContainer, TilingContainer, TilingWindow,
    WindowContainer, Workspace,
  },
  traits::{
    CommonGetters, TilingDirectionGetters, TilingSizeGetters,
    WindowGetters,
  },
  wm_state::WmState,
};

pub const MOCK_MONITOR_WIDTH: i32 = 1680;
pub const MOCK_MONITOR_HEIGHT: i32 = 1050;
pub const MOCK_TASKBAR_HEIGHT: i32 = 50;
pub const MOCK_DPI: u32 = 96;
pub const MOCK_SCALE_FACTOR: f32 = 1.0;
pub const MOCK_WINDOW_WIDTH: i32 = 300;
pub const MOCK_WINDOW_HEIGHT: i32 = 200;

pub fn mock_bounds() -> Rect {
  Rect::from_xy(0, 0, MOCK_MONITOR_WIDTH, MOCK_MONITOR_HEIGHT)
}

pub fn mock_working_area() -> Rect {
  Rect::from_xy(
    0,
    0,
    MOCK_MONITOR_WIDTH,
    MOCK_MONITOR_HEIGHT - MOCK_TASKBAR_HEIGHT,
  )
}

pub fn mock_window_rect() -> Rect {
  Rect::from_xy(0, 0, MOCK_WINDOW_WIDTH, MOCK_WINDOW_HEIGHT)
}

pub fn mock_border_delta() -> RectDelta {
  RectDelta::zero()
}

impl WmState {
  /// Creates a mock `WmState` with the given monitors, where the first
  /// monitor has focus.
  ///
  /// The state is never dropped, since that calls platform APIs to restore
  /// its windows.
  pub fn mock(monitors: Vec<Monitor>) -> ManuallyDrop<Self> {
    let (event_tx, _) = mpsc::unbounded_channel();
    let (exit_tx, _) = mpsc::unbounded_channel();
    let state = Self::new(Dispatcher::mock(), event_tx, exit_tx);

    for monitor in monitors {
      attach_container(
        &monitor.into(),
        &state.root_container.clone().into(),
        None,
      )
      .unwrap();
    }

    ManuallyDrop::new(state)
  }

  /// Gets a window by its title.
  pub fn window_by_title(&self, title: &str) -> WindowContainer {
    self
      .windows()
      .into_iter()
      .find(|window| window.native_properties().title == title)
      .unwrap_or_else(|| panic!("No window with title '{title}'."))
  }

  /// Gets a description of a workspace's layout. See [`layout`].
  pub fn workspace_layout(&self, name: &str) -> String {
    layout(&self.workspace_by_name(name).unwrap().into())
  }

  /// Gets the names of the workspaces on each monitor, where the displayed
  /// workspace is marked with an asterisk.
  pub fn workspace_names(&self) -> Vec<Vec<String>> {
    self
      .monitors()
      .iter()
      .map(|monitor| {
        monitor
          .workspaces()
          .iter()
          .map(|workspace| {
            let marker = if workspace.is_displayed() { "*" } else { "" };
            format!("{}{marker}", workspace.config().name)
          })
          .collect()
      })
      .collect()
  }
}

/// Describes a container's layout by its tiling directions and window
/// titles (e.g. `H[a V[b c]]`). Non-tiling windows are in parentheses.
pub fn layout(container: &Container) -> String {
  if let Ok(parent) = container.as_direction_container() {
    let direction = match parent.tiling_direction() {
      TilingDirection::Horizontal => "H",
      TilingDirection::Vertical => "V",
    };

    let children =
      parent.children().iter().map(layout).collect::<Vec<_>>();

    return format!("{direction}[{}]", children.join(" "));
  }

  let window = container.as_window_container().unwrap();
  let title = window.native_properties().title;

  match window {
    WindowContainer::TilingWindow(_) => title,
    WindowContainer::NonTilingWindow(_) => format!("({title})"),
  }
}

#[bon]
impl Monitor {
  #[builder]
  pub fn mock(
    #[builder(default = String::new())] device_name: String,
    #[builder(default = mock_bounds())] bounds: Rect,
    #[builder(default = mock_working_area())] working_area: Rect,
    #[builder(default = MOCK_DPI)] dpi: u32,
    #[builder(default = MOCK_SCALE_FACTOR)] scale_factor: f32,
    #[builder(default = Display::mock())] native: Display,
    #[builder(default = vec![])] workspaces: Vec<Workspace>,
  ) -> Self {
    let properties = NativeMonitorProperties::mock()
      .device_name(device_name)
      .bounds(bounds)
      .working_area(working_area)
      .dpi(dpi)
      .scale_factor(scale_factor)
      .call();

    let monitor = Self::new(native, properties);

    for workspace in workspaces {
      attach_container(&workspace.into(), &monitor.clone().into(), None)
        .unwrap();
    }

    monitor
  }
}

#[bon]
impl NativeMonitorProperties {
  #[builder]
  pub fn mock(
    #[builder(default = String::new())] device_name: String,
    #[builder(default = mock_bounds())] bounds: Rect,
    #[builder(default = mock_working_area())] working_area: Rect,
    #[builder(default = MOCK_DPI)] dpi: u32,
    #[builder(default = MOCK_SCALE_FACTOR)] scale_factor: f32,
  ) -> Self {
    Self {
      device_name,
      bounds,
      working_area,
      dpi,
      scale_factor,
      #[cfg(target_os = "macos")]
      device_uuid: String::new(),
      #[cfg(target_os = "windows")]
      handle: 0,
      #[cfg(target_os = "windows")]
      hardware_id: None,
      #[cfg(target_os = "windows")]
      device_path: None,
    }
  }
}

#[bon]
impl NativeWindowProperties {
  #[builder]
  pub fn mock(
    #[builder(default = String::new())] title: String,
    #[builder(default = String::new())] process_name: String,
    // LINT: `class_name` is only used on Windows.
    #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
    #[builder(default = String::new())]
    class_name: String,
    #[builder(default = mock_window_rect())] frame: Rect,
    #[builder(default = false)] is_minimized: bool,
    #[builder(default = false)] is_maximized: bool,
    #[builder(default = true)] is_resizable: bool,
  ) -> Self {
    Self {
      title,
      process_name,
      frame,
      is_minimized,
      is_maximized,
      is_resizable,
      #[cfg(target_os = "windows")]
      class_name,
      #[cfg(target_os = "windows")]
      shadow_borders: mock_border_delta(),
    }
  }
}

#[bon]
impl NonTilingWindow {
  #[builder]
  pub fn mock(
    #[builder(default = String::new())] title: String,
    #[builder(default = String::new())] process_name: String,
    #[builder(default = mock_window_rect())] floating_placement: Rect,
    #[builder(default = WindowState::Floating(FloatingStateConfig::default()))]
    state: WindowState,
    #[builder(default = NativeWindow::mock())] native: NativeWindow,
  ) -> Self {
    let properties = NativeWindowProperties::mock()
      .title(title)
      .process_name(process_name)
      .frame(floating_placement.clone())
      .call();

    Self::new(
      None,
      native,
      properties,
      state,
      None,
      mock_border_delta(),
      None,
      floating_placement,
      false,
      vec![],
      None,
    )
  }
}

#[bon]
impl SplitContainer {
  #[builder]
  #[allow(clippy::cast_precision_loss)]
  pub fn mock(
    #[builder(default = TilingDirection::Horizontal)]
    tiling_direction: TilingDirection,
    #[builder(default = GapsConfig::default())] gaps_config: GapsConfig,
    #[builder(default = vec![])] tiling_containers: Vec<TilingContainer>,
  ) -> Self {
    let split = Self::new(tiling_direction, gaps_config);

    for child in tiling_containers {
      attach_container(&child.into(), &split.clone().into(), None)
        .unwrap();
    }

    split
  }
}

#[bon]
impl TilingWindow {
  #[builder]
  pub fn mock(
    #[builder(default = 1.0)] tiling_size: f32,
    #[builder(default = String::new())] title: String,
    #[builder(default = String::new())] process_name: String,
    #[builder(default = mock_window_rect())] floating_placement: Rect,
    #[builder(default = GapsConfig::default())] gaps_config: GapsConfig,
    #[builder(default = NativeWindow::mock())] native: NativeWindow,
  ) -> Self {
    let properties = NativeWindowProperties::mock()
      .title(title)
      .process_name(process_name)
      .frame(floating_placement.clone())
      .call();

    let window = Self::new(
      None,
      native,
      properties,
      None,
      mock_border_delta(),
      floating_placement,
      false,
      gaps_config,
      vec![],
      None,
    );

    window.set_tiling_size(tiling_size);

    window
  }
}

#[bon]
impl Workspace {
  #[builder]
  pub fn mock(
    #[builder(default = "1".to_string())] name: String,
    display_name: Option<String>,
    bind_to_monitor: Option<u32>,
    #[builder(default = false)] keep_alive: bool,
    #[builder(default = TilingDirection::Horizontal)]
    tiling_direction: TilingDirection,
    #[builder(default = GapsConfig::default())] gaps_config: GapsConfig,
    #[builder(default = vec![])] tiling_containers: Vec<TilingContainer>,
    #[builder(default = vec![])] non_tiling_windows: Vec<NonTilingWindow>,
  ) -> Self {
    let config = WorkspaceConfig {
      name,
      display_name,
      bind_to_monitor,
      keep_alive,
    };

    let workspace = Self::new(config, gaps_config, tiling_direction);

    for child in tiling_containers {
      attach_container(&child.into(), &workspace.clone().into(), None)
        .unwrap();
    }

    for child in non_tiling_windows {
      attach_container(&child.into(), &workspace.clone().into(), None)
        .unwrap();
    }

    workspace
  }
}
