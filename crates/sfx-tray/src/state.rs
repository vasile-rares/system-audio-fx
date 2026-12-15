//! `tray.json`: the tray's own settings (D-58, D-60).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sfx_ipc::paths::normalize_endpoint_id;

use crate::files::write_atomic;

pub const STATE_VERSION: u32 = 1;

/// What an application rule replaced on an endpoint, kept so that it can be put back, also
/// after the tray was restarted in the middle of a game (D-61).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleBase {
    /// The text of the endpoint's own config file before the rule; `None` when it had none.
    pub before: Option<String>,
    /// The preset that counted as current before the rule.
    #[serde(default)]
    pub before_preset: Option<String>,
    /// What the rule wrote. The old file is put back only while the file still holds this: if
    /// the owner changed it meanwhile, that choice stays.
    pub written: String,
    /// The preset the rule applied.
    pub preset: String,
}

/// What the tray remembers about one endpoint (`default` stands for the shared files of an
/// installation with no endpoint registered).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceState {
    /// The last preset applied (it counts as current only while the config still equals it).
    pub current_preset: Option<String>,
    /// Set while an application rule is in force on this endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_base: Option<RuleBase>,
}

/// "This preset in this case". Written by hand for now. At least one of `device` and `app`:
/// - only `device` (D-60): applied when the tray starts, to an endpoint that has no config file
///   of its own yet;
/// - `app` (D-51, D-61): applied while a program of that name has an audio session on the
///   endpoint (on that `device` if one is given, else on any managed endpoint where it plays),
///   and taken back about 3 s after the session ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The endpoint's GUID, as in `sfx-ctl device list`; braces and capitals are fine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    /// The program's exe file name, case-insensitive: `valorant.exe`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    pub preset: String,
    /// A reminder for whoever reads the file; the tray does not use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A global keyboard shortcut (D-62), written by hand: `keys` like `Ctrl+Alt+1`, and exactly one
/// of `preset` (apply that one) and `action` (`next` or `previous`: the next or previous good
/// preset, in the order of the menu). It acts on `device` when given, else on the Windows
/// default playback device (D-60).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub keys: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

/// What the tray remembers between runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayState {
    pub version: u32,
    /// Per endpoint, by its GUID (or `default`).
    pub devices: BTreeMap<String, DeviceState>,
    pub rules: Vec<Rule>,
    pub hotkeys: Vec<Hotkey>,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            devices: BTreeMap::new(),
            rules: Vec::new(),
            hotkeys: Vec::new(),
        }
    }
}

impl TrayState {
    /// A missing or unreadable file is the default state: the tray must start anyway.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        write_atomic(path, &text)
    }

    /// The last preset applied to this endpoint.
    pub fn current_preset(&self, endpoint: &str) -> Option<&str> {
        self.devices
            .get(endpoint)
            .and_then(|device| device.current_preset.as_deref())
    }

    pub fn set_current_preset(&mut self, endpoint: &str, preset: &str) {
        self.devices
            .entry(endpoint.to_string())
            .or_default()
            .current_preset = Some(preset.to_string());
    }

    /// The application rule in force on this endpoint, if any.
    pub fn rule_base(&self, endpoint: &str) -> Option<&RuleBase> {
        self.devices.get(endpoint)?.rule_base.as_ref()
    }

    /// Forgets the application rule of this endpoint, without putting anything back.
    pub fn forget_rule(&mut self, endpoint: &str) {
        if let Some(device) = self.devices.get_mut(endpoint) {
            device.rule_base = None;
        }
    }

    /// The install service followed a device to a new endpoint GUID (D-71): what is filed under
    /// `from` (the remembered preset, the rule in force, the rules and shortcuts that name it)
    /// moves to `to`. Doing it again changes nothing. `true` if something changed.
    pub fn move_endpoint(&mut self, from: &str, to: &str) -> bool {
        let mut changed = false;
        if !self.devices.contains_key(to)
            && let Some(state) = self.devices.remove(from)
        {
            self.devices.insert(to.to_string(), state);
            changed = true;
        }
        let names_from = |text: &str| normalize_endpoint_id(text).as_deref() == Some(from);
        let rule_devices = self.rules.iter_mut().map(|r| &mut r.device);
        let hotkey_devices = self.hotkeys.iter_mut().map(|h| &mut h.device);
        for device in rule_devices.chain(hotkey_devices) {
            if device.as_deref().is_some_and(names_from) {
                *device = Some(to.to_string());
                changed = true;
            }
        }
        changed
    }

    /// Forgets what was remembered about this endpoint's preset.
    pub fn forget_preset(&mut self, endpoint: &str) {
        if let Some(device) = self.devices.get_mut(endpoint) {
            device.current_preset = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("sfx-tray-state-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_the_default_state() {
        let dir = temp("missing");
        let state = TrayState::load(&dir.join("tray.json"));
        assert_eq!(state, TrayState::default());
        assert_eq!(state.current_preset("default"), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_file_is_the_default_state_not_an_error() {
        let dir = temp("broken");
        let path = dir.join("tray.json");
        fs::write(&path, "{ not json").unwrap();
        assert_eq!(TrayState::load(&path), TrayState::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_was_saved_is_loaded() {
        let dir = temp("round");
        let path = dir.join("tray.json");
        let mut state = TrayState::default();
        state.set_current_preset("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7", "Bass boost");
        state.rules.push(Rule {
            device: Some("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into()),
            app: Some("valorant.exe".into()),
            preset: "Vocal".into(),
            name: Some("HyperX".into()),
        });
        state.devices.entry("a".into()).or_default().rule_base = Some(RuleBase {
            before: Some("{}".into()),
            before_preset: Some("Flat".into()),
            written: "{ }".into(),
            preset: "Vocal".into(),
        });
        state.save(&path).unwrap();
        assert_eq!(TrayState::load(&path), state);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""version": 1"#), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkeys_are_written_by_hand_and_kept_when_the_tray_saves() {
        let dir = temp("hotkeys");
        let path = dir.join("tray.json");
        fs::write(
            &path,
            r#"{ "hotkeys": [ { "keys": "Ctrl+Alt+1", "preset": "Flat" },
                              { "keys": "Ctrl+Alt+Right", "action": "next", "device": "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7" } ] }"#,
        )
        .unwrap();
        let mut state = TrayState::load(&path);
        assert_eq!(state.hotkeys.len(), 2);
        assert_eq!(state.hotkeys[0].preset.as_deref(), Some("Flat"));
        assert_eq!(state.hotkeys[1].action.as_deref(), Some("next"));
        state.set_current_preset("a", "Flat");
        state.save(&path).unwrap();
        assert_eq!(TrayState::load(&path).hotkeys, state.hotkeys);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_old_single_current_preset_is_ignored_and_the_file_still_loads() {
        let dir = temp("old");
        let path = dir.join("tray.json");
        fs::write(&path, r#"{ "version": 1, "current_preset": "Mine" }"#).unwrap();
        let state = TrayState::load(&path);
        assert_eq!(state, TrayState::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rules_are_written_by_hand_without_the_optional_name() {
        let dir = temp("rules");
        let path = dir.join("tray.json");
        fs::write(
            &path,
            r#"{ "rules": [ { "device": "{C9E83F64-F4FB-4F1D-BD20-5F7B69587FC7}", "preset": "Flat" } ] }"#,
        )
        .unwrap();
        let state = TrayState::load(&path);
        assert_eq!(state.rules.len(), 1);
        assert_eq!(state.rules[0].preset, "Flat");
        assert_eq!(state.rules[0].app, None);
        assert_eq!(state.rules[0].name, None);
        assert!(!fs::read_to_string(&path).unwrap().contains("version"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rule_may_name_only_an_app() {
        let rule: Rule =
            serde_json::from_str(r#"{ "app": "Valorant.exe", "preset": "Flat" }"#).unwrap();
        assert_eq!(rule.device, None);
        assert_eq!(rule.app.as_deref(), Some("Valorant.exe"));
        let text = serde_json::to_string(&rule).unwrap();
        assert!(!text.contains("device"), "{text}");
    }

    #[test]
    fn a_state_without_a_rule_base_does_not_write_one() {
        let mut state = TrayState::default();
        state.set_current_preset("a", "Flat");
        let text = serde_json::to_string(&state).unwrap();
        assert!(!text.contains("rule_base"), "{text}");
    }

    #[test]
    fn each_endpoint_remembers_its_own_preset() {
        let mut state = TrayState::default();
        state.set_current_preset("a", "Flat");
        state.set_current_preset("b", "Loud");
        assert_eq!(state.current_preset("a"), Some("Flat"));
        assert_eq!(state.current_preset("b"), Some("Loud"));
        state.forget_preset("a");
        assert_eq!(state.current_preset("a"), None);
        assert_eq!(state.current_preset("b"), Some("Loud"));
    }

    #[test]
    fn a_followed_device_takes_its_preset_its_rules_and_its_shortcuts_along() {
        const OLD: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        const NEW: &str = "dfd03a1c-77cf-433c-beb7-d1432d5f06bb";
        let mut state = TrayState::default();
        state.set_current_preset(OLD, "Flat");
        state.rules.push(Rule {
            device: Some(format!("{{{}}}", OLD.to_uppercase())),
            app: None,
            preset: "Bass boost".into(),
            name: None,
        });
        state.hotkeys.push(Hotkey {
            keys: "Ctrl+Alt+F9".into(),
            preset: Some("Flat".into()),
            action: None,
            device: Some(OLD.into()),
        });
        state.hotkeys.push(Hotkey {
            keys: "Ctrl+Alt+F10".into(),
            preset: Some("Flat".into()),
            action: None,
            device: None,
        });

        assert!(state.move_endpoint(OLD, NEW));
        assert_eq!(state.current_preset(NEW), Some("Flat"));
        assert_eq!(state.current_preset(OLD), None);
        assert_eq!(state.rules[0].device.as_deref(), Some(NEW));
        assert_eq!(state.hotkeys[0].device.as_deref(), Some(NEW));
        assert_eq!(state.hotkeys[1].device, None);
        assert!(
            !state.move_endpoint(OLD, NEW),
            "the second time changes nothing"
        );
    }

    #[test]
    fn a_new_endpoint_that_already_has_a_state_keeps_it() {
        let mut state = TrayState::default();
        state.set_current_preset("a", "Old");
        state.set_current_preset("b", "Own");
        assert!(!state.move_endpoint("a", "b"));
        assert_eq!(state.current_preset("b"), Some("Own"));
    }
}
