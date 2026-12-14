//! What the tray's menu shows and what its items do, without any window (D-59).

use sfx_ipc::protocol::PresetsResult;

pub const OPEN_FOLDER_ID: &str = "open-presets-folder";
pub const AUTOSTART_ID: &str = "autostart";
pub const EXIT_ID: &str = "exit";
const PRESET_PREFIX: &str = "preset:";

/// The id of the menu item of a preset.
pub fn preset_id(name: &str) -> String {
    format!("{PRESET_PREFIX}{name}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetItem {
    pub name: String,
    pub current: bool,
}

/// Everything the menu shows. The tray rebuilds the menu when a new model differs from the
/// one on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub presets: Vec<PresetItem>,
    pub autostart: bool,
}

impl MenuModel {
    /// Only the presets that can be applied are offered (D-58).
    pub fn new(presets: &PresetsResult, autostart: bool) -> Self {
        Self {
            presets: presets
                .presets
                .iter()
                .filter(|preset| preset.ok)
                .map(|preset| PresetItem {
                    name: preset.name.clone(),
                    current: preset.current,
                })
                .collect(),
            autostart,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    ApplyPreset(String),
    OpenPresetsFolder,
    ToggleAutostart,
    Exit,
}

/// What the click on the item with this id means.
pub fn action_for(id: &str) -> Option<Action> {
    match id {
        OPEN_FOLDER_ID => Some(Action::OpenPresetsFolder),
        AUTOSTART_ID => Some(Action::ToggleAutostart),
        EXIT_ID => Some(Action::Exit),
        _ => id
            .strip_prefix(PRESET_PREFIX)
            .filter(|name| !name.is_empty())
            .map(|name| Action::ApplyPreset(name.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_ipc::protocol::{PresetEntry, PresetsResult};

    fn entry(name: &str, ok: bool, current: bool) -> PresetEntry {
        PresetEntry {
            name: name.into(),
            ok,
            error: (!ok).then(|| "broken".to_string()),
            current,
        }
    }

    #[test]
    fn the_model_shows_the_good_presets_only_in_the_order_given() {
        let list = PresetsResult {
            presets: vec![
                entry("Bass boost", true, false),
                entry("Broken", false, false),
                entry("Flat", true, true),
            ],
        };
        let model = MenuModel::new(&list, true);
        let names: Vec<_> = model
            .presets
            .iter()
            .map(|p| (p.name.as_str(), p.current))
            .collect();
        assert_eq!(names, [("Bass boost", false), ("Flat", true)]);
        assert!(model.autostart);
    }

    #[test]
    fn a_change_of_the_current_preset_or_of_autostart_is_a_different_model() {
        let one = PresetsResult {
            presets: vec![entry("Flat", true, false)],
        };
        let other = PresetsResult {
            presets: vec![entry("Flat", true, true)],
        };
        assert_ne!(MenuModel::new(&one, false), MenuModel::new(&other, false));
        assert_ne!(MenuModel::new(&one, false), MenuModel::new(&one, true));
        assert_eq!(MenuModel::new(&one, false), MenuModel::new(&one, false));
    }

    #[test]
    fn ids_of_the_items_map_to_actions() {
        assert_eq!(
            action_for(&preset_id("Bass boost")),
            Some(Action::ApplyPreset("Bass boost".into()))
        );
        assert_eq!(action_for(OPEN_FOLDER_ID), Some(Action::OpenPresetsFolder));
        assert_eq!(action_for(AUTOSTART_ID), Some(Action::ToggleAutostart));
        assert_eq!(action_for(EXIT_ID), Some(Action::Exit));
    }

    #[test]
    fn an_id_nobody_made_is_no_action() {
        assert_eq!(action_for("what"), None);
        assert_eq!(action_for("preset:"), None);
        assert_eq!(action_for(""), None);
    }
}
