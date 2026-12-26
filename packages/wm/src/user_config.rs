use std::{collections::HashMap, env, fs, path::PathBuf};

use anyhow::{Context, Result};
use wm_common::{
  InvokeCommand, KeybindingConfig, MatchType, ParsedConfig, TilingLayout,
  WindowMatchConfig, WindowRuleConfig, WindowRuleEvent, WorkspaceConfig,
};

use crate::{
  models::{Monitor, NativeWindowProperties, WindowContainer, Workspace},
  traits::{CommonGetters, WindowGetters},
};

/// Resource string for the sample config file.
const SAMPLE_CONFIG: &str =
  include_str!("../../../resources/assets/sample-config.yaml");

#[derive(Debug)]
pub struct UserConfig {
  /// Path to the user config file.
  pub path: PathBuf,

  /// Parsed user config value.
  pub value: ParsedConfig,

  /// Unparsed user config string.
  pub value_str: String,

  /// Hashmap of window rule event types (e.g. `WindowRuleEvent::Manage`)
  /// and the corresponding window rules of that type.
  window_rules_by_event: HashMap<WindowRuleEvent, Vec<WindowRuleConfig>>,
}

impl UserConfig {
  /// Creates an instance of `UserConfig`. Reads and validates the user
  /// config from the given path.
  ///
  /// Creates a new config file from sample if it doesn't exist.
  pub fn new(config_path: Option<PathBuf>) -> anyhow::Result<Self> {
    let default_config_path = home::home_dir()
      .context("Unable to get home directory.")?
      .join(".glzr/glazewm/config.yaml");

    let config_path = config_path
      .or_else(|| env::var("GLAZEWM_CONFIG_PATH").ok().map(PathBuf::from))
      .unwrap_or(default_config_path);

    let (config_value, config_str) = Self::read(&config_path)?;

    let window_rules_by_event = Self::window_rules_by_event(&config_value);

    Ok(Self {
      path: config_path,
      value: config_value,
      value_str: config_str,
      window_rules_by_event,
    })
  }

  /// Reads and validates the user config from the given path.
  ///
  /// Creates a new config file from sample if it doesn't exist.
  fn read(
    config_path: &PathBuf,
  ) -> anyhow::Result<(ParsedConfig, String)> {
    if !config_path.exists() {
      Self::create_sample(config_path)?;
    }

    let config_str = fs::read_to_string(config_path)
      .context("Unable to read config file.")?;

    // TODO: Improve error formatting of serde_yaml errors. Something
    // similar to https://github.com/AlexanderThaller/format_serde_error
    let config_value = serde_yaml::from_str(&config_str)?;

    Ok((config_value, config_str))
  }

  /// Initializes a new config file from the sample config resource.
  fn create_sample(config_path: &PathBuf) -> Result<()> {
    let parent_dir =
      config_path.parent().context("Invalid config path.")?;

    fs::create_dir_all(parent_dir).with_context(|| {
      format!("Unable to create directory {}.", &config_path.display())
    })?;

    fs::write(config_path, SAMPLE_CONFIG).with_context(|| {
      format!("Unable to write to {}.", config_path.display())
    })?;

    Ok(())
  }

  pub fn reload(&mut self) -> anyhow::Result<()> {
    let (config_value, config_str) = Self::read(&self.path)?;

    self.window_rules_by_event =
      Self::window_rules_by_event(&config_value);
    self.value = config_value;
    self.value_str = config_str;

    Ok(())
  }

  fn default_window_rules(
    config_value: &ParsedConfig,
  ) -> Vec<WindowRuleConfig> {
    let mut window_rules = Vec::new();

    let floating_defaults =
      &config_value.window_behavior.state_defaults.floating;

    // Default float rules.
    window_rules.push(WindowRuleConfig {
      commands: vec![InvokeCommand::SetFloating {
        centered: Some(floating_defaults.centered),
        shown_on_top: Some(floating_defaults.shown_on_top),
        x_pos: None,
        y_pos: None,
        width: None,
        height: None,
      }],
      match_window: vec![
        WindowMatchConfig {
          window_class: Some(MatchType::Equals { equals:
          // W10/W11 system dialog shown when moving and deleting files.
          "OperationStatusWindow".to_string(),
        }),
          ..WindowMatchConfig::default()
        },
        WindowMatchConfig {
          window_class: Some(MatchType::Equals { equals:
          // W10/W11 system dialogs (e.g. File Explorer save/open dialog).
          "#32770".to_string(),
        }),
          ..WindowMatchConfig::default()
        },
      ],
      on: vec![WindowRuleEvent::Manage],
      run_once: true,
    });

    // Default ignore rules.
    window_rules.push(WindowRuleConfig {
      commands: vec![InvokeCommand::Ignore],
      match_window: Self::shell_overlays(),
      on: vec![WindowRuleEvent::Manage],
      run_once: true,
    });

    window_rules
  }

  /// OS overlays that are never managed and that close (or misbehave) if
  /// focus is taken from them.
  fn shell_overlays() -> Vec<WindowMatchConfig> {
    [
      "SearchApp",
      "SearchHost",
      "ShellExperienceHost",
      // W10/11 start menu.
      "StartMenuExperienceHost",
      // W10/11 screen snipping tool.
      "ScreenClippingHost",
      // W11 lock screen.
      "LockApp",
    ]
    .into_iter()
    .map(|process_name| WindowMatchConfig {
      window_process: Some(MatchType::Equals {
        equals: process_name.to_string(),
      }),
      ..WindowMatchConfig::default()
    })
    .collect()
  }

  fn window_rules_by_event(
    config_value: &ParsedConfig,
  ) -> HashMap<WindowRuleEvent, Vec<WindowRuleConfig>> {
    let mut window_rules_by_event = HashMap::new();

    // Combine user-defined window rules with the default ones.
    let default_window_rules = Self::default_window_rules(config_value);
    let all_window_rules = config_value
      .window_rules
      .iter()
      .chain(default_window_rules.iter());

    for window_rule in all_window_rules {
      for event_type in &window_rule.on {
        window_rules_by_event
          .entry(event_type.clone())
          .or_insert_with(Vec::new)
          .push(window_rule.clone());
      }
    }

    window_rules_by_event
  }

  /// Window rules that should be applied to the window when the given
  /// event occurs.
  pub fn pending_window_rules(
    &self,
    window: &WindowContainer,
    event: &WindowRuleEvent,
  ) -> Vec<WindowRuleConfig> {
    let done_window_rules = window.done_window_rules();

    self
      .matching_window_rules(&window.native_properties(), event)
      // Skip if window has already ran the rule.
      .filter(|rule| !done_window_rules.contains(rule))
      .cloned()
      .collect()
  }

  /// Whether a window rule decides where a new window goes, either by
  /// moving it to a workspace or by leaving it unmanaged.
  pub fn has_placement_rule(
    &self,
    properties: &NativeWindowProperties,
  ) -> bool {
    self
      .matching_window_rules(properties, &WindowRuleEvent::Manage)
      .flat_map(|rule| &rule.commands)
      .any(|command| match command {
        InvokeCommand::Ignore => true,
        // Every other `move` argument targets a workspace.
        InvokeCommand::Move(args) => args.direction.is_none(),
        _ => false,
      })
  }

  /// Whether `focus_follows_cursor` should be paused while a window with
  /// the given properties has native focus.
  pub fn is_focus_follows_cursor_paused_by(
    &self,
    properties: &NativeWindowProperties,
  ) -> bool {
    self
      .value
      .general
      .focus_follows_cursor_pause_when_focused
      .iter()
      .chain(&Self::shell_overlays())
      .any(|match_config| Self::is_window_match(match_config, properties))
  }

  /// Window rules for the given event that match a window with the given
  /// properties.
  fn matching_window_rules<'a>(
    &'a self,
    properties: &'a NativeWindowProperties,
    event: &WindowRuleEvent,
  ) -> impl Iterator<Item = &'a WindowRuleConfig> {
    self
      .window_rules_by_event
      .get(event)
      .into_iter()
      .flatten()
      .filter(move |rule| {
        rule.match_window.iter().any(|match_config| {
          Self::is_window_match(match_config, properties)
        })
      })
  }

  /// Whether a window with the given properties meets all criteria of the
  /// match config.
  fn is_window_match(
    match_config: &WindowMatchConfig,
    properties: &NativeWindowProperties,
  ) -> bool {
    let is_process_match = match_config
      .window_process
      .as_ref()
      .is_none_or(|match_type| {
        // TODO: Temp fix for matching Zebar on both platforms with
        // the same process name. Consider using lowercase for every
        // `equals` match type.
        if properties.process_name == "Zebar" {
          match_type.is_match("Zebar") || match_type.is_match("zebar")
        } else {
          match_type.is_match(&properties.process_name)
        }
      });

    let is_class_match = {
      #[cfg(target_os = "windows")]
      {
        match_config.window_class.as_ref().is_none_or(|match_type| {
          match_type.is_match(&properties.class_name)
        })
      }
      #[cfg(not(target_os = "windows"))]
      {
        match_config.window_class.is_none()
      }
    };

    let is_title_match = match_config
      .window_title
      .as_ref()
      .is_none_or(|match_type| match_type.is_match(&properties.title));

    is_process_match && is_class_match && is_title_match
  }

  /// Whether new tiling windows should be arranged in a dwindle layout.
  pub fn is_dwindle_layout(&self) -> bool {
    self.value.window_behavior.tiling_layout == TilingLayout::Dwindle
  }

  pub fn inactive_workspace_configs(
    &self,
    active_workspaces: &[Workspace],
  ) -> Vec<&WorkspaceConfig> {
    self
      .value
      .workspaces
      .iter()
      .filter(|config| {
        !active_workspaces
          .iter()
          .any(|workspace| workspace.config().name == config.name)
      })
      .collect()
  }

  pub fn workspace_config_for_monitor(
    &self,
    monitor: &Monitor,
    active_workspaces: &[Workspace],
  ) -> Option<&WorkspaceConfig> {
    let inactive_configs =
      self.inactive_workspace_configs(active_workspaces);

    inactive_configs.into_iter().find(|&config| {
      config
        .bind_to_monitor
        .as_ref()
        .is_some_and(|monitor_index| {
          monitor.index() == *monitor_index as usize
        })
    })
  }

  /// Gets the first inactive workspace config, prioritizing configs that
  /// don't have a monitor binding.
  pub fn next_inactive_workspace_config(
    &self,
    active_workspaces: &[Workspace],
  ) -> Option<&WorkspaceConfig> {
    let inactive_configs =
      self.inactive_workspace_configs(active_workspaces);

    inactive_configs
      .iter()
      .find(|config| config.bind_to_monitor.is_none())
      .or(inactive_configs.first())
      .copied()
  }

  pub fn workspace_config_index(
    &self,
    workspace_name: &str,
  ) -> Option<usize> {
    self
      .value
      .workspaces
      .iter()
      .position(|config| config.name == workspace_name)
  }

  pub fn sort_workspaces(&self, workspaces: &mut [Workspace]) {
    workspaces.sort_by_key(|workspace| {
      self.workspace_config_index(&workspace.config().name)
    });
  }

  /// Keybinding configs that should be active for the current binding mode
  /// and pause state.
  ///
  /// When paused, only the configs with `InvokeCommand::WmTogglePause` are
  /// returned so that unpausing remains possible.
  pub fn active_keybinding_configs(
    &self,
    binding_modes: &[wm_common::BindingModeConfig],
    is_paused: bool,
  ) -> impl Iterator<Item = KeybindingConfig> {
    let source_configs = if let Some(first_mode) = binding_modes.first() {
      &first_mode.keybindings
    } else {
      &self.value.keybindings
    }
    .clone();

    source_configs.into_iter().filter(move |kb| {
      if is_paused {
        kb.commands
          .contains(&wm_common::InvokeCommand::WmTogglePause)
      } else {
        true
      }
    })
  }
}

#[cfg(test)]
impl UserConfig {
  /// Creates a mock `UserConfig` from a YAML string.
  pub fn mock(config_str: &str) -> Self {
    let value: ParsedConfig = serde_yaml::from_str(config_str).unwrap();

    Self {
      path: PathBuf::new(),
      window_rules_by_event: Self::window_rules_by_event(&value),
      value,
      value_str: config_str.to_string(),
    }
  }
}

#[cfg(test)]
mod tests {
  use wm_common::{
    MatchType, SpawnTarget, TilingLayout, WindowMatchConfig,
  };

  use super::{UserConfig, SAMPLE_CONFIG};
  use crate::models::NativeWindowProperties;

  fn process(name: &str) -> NativeWindowProperties {
    NativeWindowProperties::mock()
      .process_name(name.to_string())
      .call()
  }

  #[test]
  fn new_options_default_to_upstream_behavior() {
    let without_options = UserConfig::mock(
      "general: { focus_follows_cursor: true }\n\
       window_behavior: { initial_state: 'tiling' }",
    );

    for config in [without_options, UserConfig::mock(SAMPLE_CONFIG)] {
      let behavior = &config.value.window_behavior;
      assert_eq!(behavior.spawn_on, SpawnTarget::Focused);
      assert_eq!(behavior.tiling_layout, TilingLayout::Default);
      assert_eq!(
        config.value.general.focus_follows_cursor_pause_when_focused,
        vec![]
      );
    }
  }

  #[test]
  fn parses_new_options() {
    let config = UserConfig::mock(
      "
      general:
        focus_follows_cursor_pause_when_focused:
          - window_process: { equals: 'Flow.Launcher' }
      window_behavior:
        spawn_on: 'cursor'
        tiling_layout: 'dwindle'
      ",
    );

    let behavior = &config.value.window_behavior;
    assert_eq!(behavior.spawn_on, SpawnTarget::Cursor);
    assert_eq!(behavior.tiling_layout, TilingLayout::Dwindle);
    assert_eq!(
      config.value.general.focus_follows_cursor_pause_when_focused,
      vec![WindowMatchConfig {
        window_process: Some(MatchType::Equals {
          equals: "Flow.Launcher".to_string(),
        }),
        ..WindowMatchConfig::default()
      }]
    );

    let config =
      UserConfig::mock("window_behavior: { spawn_on: 'window_monitor' }");
    assert_eq!(
      config.value.window_behavior.spawn_on,
      SpawnTarget::WindowMonitor
    );
  }

  #[test]
  fn detects_placement_rules() {
    let config = UserConfig::mock(
      "
      window_rules:
        - commands: ['move --workspace 2']
          match: [{ window_process: { equals: 'to_workspace' } }]
        - commands: ['ignore']
          match: [{ window_process: { equals: 'ignored' } }]
        - commands: ['set-floating', 'move --direction left']
          match: [{ window_process: { equals: 'other' } }]
        - commands: ['move --workspace 2']
          match: [{ window_process: { equals: 'on_focus' } }]
          on: ['focus']
      ",
    );

    assert!(config.has_placement_rule(&process("to_workspace")));
    assert!(config.has_placement_rule(&process("ignored")));
    assert!(!config.has_placement_rule(&process("other")));
    assert!(!config.has_placement_rule(&process("on_focus")));
    assert!(!config.has_placement_rule(&process("unmatched")));
  }

  #[test]
  fn pauses_focus_follows_cursor_for_overlays() {
    let config = UserConfig::mock(
      "
      general:
        focus_follows_cursor_pause_when_focused:
          - window_process: { equals: 'Flow.Launcher' }
          - window_process: { equals: 'zebar' }
            window_title: { equals: 'menu' }
      ",
    );

    let is_paused_by =
      |properties| config.is_focus_follows_cursor_paused_by(&properties);

    assert!(is_paused_by(process("Flow.Launcher")));
    assert!(is_paused_by(process("StartMenuExperienceHost")));
    assert!(!is_paused_by(process("WinarchyVitals")));

    // All criteria of an entry need to match.
    assert!(!is_paused_by(process("zebar")));
    assert!(is_paused_by(
      NativeWindowProperties::mock()
        .process_name("zebar".to_string())
        .title("menu".to_string())
        .call()
    ));
  }
}
