//! What the tray's menu shows and what its items do, without any window (D-59, D-60).

use sfx_ipc::protocol::PresetsResult;

pub const OPEN_INTERFACE_ID: &str = "open-interface";
pub const OPEN_FOLDER_ID: &str = "open-presets-folder";
pub const OPEN_SOUND_SETTINGS_ID: &str = "open-sound-settings";
pub const AUTOSTART_ID: &str = "autostart";
pub const EXIT_ID: &str = "exit";
const PRESET_PREFIX: &str = "preset:";

/// The id of the menu item of a preset: `preset:<endpoint>:<name>`, with an empty endpoint when
/// the menu is flat and the tray picks the endpoint. An endpoint's GUID has no `:`, so the
/// first `:` after the prefix ends it, whatever the preset's name holds.
pub fn preset_id(device: Option<&str>, name: &str) -> String {
    format!("{PRESET_PREFIX}{}:{name}", device.unwrap_or(""))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetItem {
    pub name: String,
    pub current: bool,
}

impl PresetItem {
    /// Only the presets that can be applied are offered (D-58).
    fn offered(presets: &PresetsResult) -> Vec<Self> {
        presets
            .presets
            .iter()
            .filter(|preset| preset.ok)
            .map(|preset| Self {
                name: preset.name.clone(),
                current: preset.current,
            })
            .collect()
    }
}

/// The presets of one endpoint, in a submenu of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMenu {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub presets: Vec<PresetItem>,
}

impl DeviceMenu {
    pub fn new(id: &str, name: &str, is_default: bool, presets: &PresetsResult) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            is_default,
            presets: PresetItem::offered(presets),
        }
    }

    /// The submenu's title; the Windows default device says so.
    pub fn label(&self) -> String {
        if self.is_default {
            format!("{} (default)", self.name)
        } else {
            self.name.clone()
        }
    }
}

/// How the presets are laid out: with zero or one managed endpoint a flat list, as before; with
/// two or more, a submenu per endpoint so the owner sees which one a click changes (D-60).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presets {
    Flat(Vec<PresetItem>),
    PerDevice(Vec<DeviceMenu>),
}

/// Everything the menu shows. The tray rebuilds the menu when a new model differs from the
/// one on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuModel {
    pub presets: Presets,
    pub autostart: bool,
}

impl MenuModel {
    pub fn flat(presets: &PresetsResult, autostart: bool) -> Self {
        Self {
            presets: Presets::Flat(PresetItem::offered(presets)),
            autostart,
        }
    }

    pub fn per_device(devices: Vec<DeviceMenu>, autostart: bool) -> Self {
        Self {
            presets: Presets::PerDevice(devices),
            autostart,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `device` is the endpoint's GUID, or `None` to let the tray pick (a flat menu).
    ApplyPreset {
        device: Option<String>,
        name: String,
    },
    /// The window of `sfx-ui` (M6): the chain editor.
    OpenInterface,
    OpenPresetsFolder,
    /// The Windows page where "Audio enhancements" is switched (D-64).
    OpenSoundSettings,
    ToggleAutostart,
    Exit,
}

/// What the click on the item with this id means.
pub fn action_for(id: &str) -> Option<Action> {
    match id {
        OPEN_INTERFACE_ID => Some(Action::OpenInterface),
        OPEN_FOLDER_ID => Some(Action::OpenPresetsFolder),
        OPEN_SOUND_SETTINGS_ID => Some(Action::OpenSoundSettings),
        AUTOSTART_ID => Some(Action::ToggleAutostart),
        EXIT_ID => Some(Action::Exit),
        _ => {
            let (device, name) = id.strip_prefix(PRESET_PREFIX)?.split_once(':')?;
            (!name.is_empty()).then(|| Action::ApplyPreset {
                device: (!device.is_empty()).then(|| device.to_string()),
                name: name.to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_ipc::protocol::{PresetEntry, PresetsResult};

    const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";

    fn entry(name: &str, ok: bool, current: bool) -> PresetEntry {
        PresetEntry {
            name: name.into(),
            ok,
            error: (!ok).then(|| "broken".to_string()),
            current,
        }
    }

    fn list(entries: Vec<PresetEntry>) -> PresetsResult {
        PresetsResult { presets: entries }
    }

    #[test]
    fn the_model_shows_the_good_presets_only_in_the_order_given() {
        let presets = list(vec![
            entry("Bass boost", true, false),
            entry("Broken", false, false),
            entry("Flat", true, true),
        ]);
        let model = MenuModel::flat(&presets, true);
        let Presets::Flat(items) = &model.presets else {
            panic!("expected a flat list");
        };
        let names: Vec<_> = items.iter().map(|p| (p.name.as_str(), p.current)).collect();
        assert_eq!(names, [("Bass boost", false), ("Flat", true)]);
        assert!(model.autostart);
    }

    #[test]
    fn a_change_of_the_current_preset_or_of_autostart_is_a_different_model() {
        let one = list(vec![entry("Flat", true, false)]);
        let other = list(vec![entry("Flat", true, true)]);
        assert_ne!(MenuModel::flat(&one, false), MenuModel::flat(&other, false));
        assert_ne!(MenuModel::flat(&one, false), MenuModel::flat(&one, true));
        assert_eq!(MenuModel::flat(&one, false), MenuModel::flat(&one, false));
    }

    #[test]
    fn a_flat_menu_and_a_menu_per_device_are_different_models() {
        let one = list(vec![entry("Flat", true, false)]);
        let device = DeviceMenu::new(HYPERX, "HyperX Cloud 2", true, &one);
        assert_ne!(
            MenuModel::flat(&one, false),
            MenuModel::per_device(vec![device], false)
        );
    }

    #[test]
    fn the_default_device_says_so_in_its_title() {
        let none = list(vec![]);
        assert_eq!(
            DeviceMenu::new(HYPERX, "HyperX Cloud 2", true, &none).label(),
            "HyperX Cloud 2 (default)"
        );
        assert_eq!(
            DeviceMenu::new(HYPERX, "VG248", false, &none).label(),
            "VG248"
        );
    }

    #[test]
    fn ids_of_the_items_map_to_actions() {
        assert_eq!(
            action_for(&preset_id(None, "Bass boost")),
            Some(Action::ApplyPreset {
                device: None,
                name: "Bass boost".into()
            })
        );
        assert_eq!(
            action_for(&preset_id(Some(HYPERX), "Bass boost")),
            Some(Action::ApplyPreset {
                device: Some(HYPERX.into()),
                name: "Bass boost".into()
            })
        );
        assert_eq!(action_for(OPEN_INTERFACE_ID), Some(Action::OpenInterface));
        assert_eq!(action_for(OPEN_FOLDER_ID), Some(Action::OpenPresetsFolder));
        assert_eq!(
            action_for(OPEN_SOUND_SETTINGS_ID),
            Some(Action::OpenSoundSettings)
        );
        assert_eq!(action_for(AUTOSTART_ID), Some(Action::ToggleAutostart));
        assert_eq!(action_for(EXIT_ID), Some(Action::Exit));
    }

    #[test]
    fn a_preset_name_with_a_colon_keeps_it() {
        assert_eq!(
            action_for(&preset_id(Some(HYPERX), "Mix: night")),
            Some(Action::ApplyPreset {
                device: Some(HYPERX.into()),
                name: "Mix: night".into()
            })
        );
    }

    #[test]
    fn an_id_nobody_made_is_no_action() {
        assert_eq!(action_for("what"), None);
        assert_eq!(action_for("preset:"), None);
        assert_eq!(action_for("preset::"), None);
        assert_eq!(action_for("preset:abc"), None);
        assert_eq!(action_for(""), None);
    }
}
