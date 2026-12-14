//! `tray.json`: the tray's own settings (D-58, D-60).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::files::write_atomic;

pub const STATE_VERSION: u32 = 1;

/// What the tray remembers about one endpoint (`default` stands for the shared files of an
/// installation with no endpoint registered).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceState {
    /// The last preset applied (it counts as current only while the config still equals it).
    pub current_preset: Option<String>,
}

/// "This endpoint gets this preset": applied when the tray starts, to an endpoint that has no
/// config file of its own yet (D-60). The owner writes these by hand for now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The endpoint's GUID, as in `sfx-ctl devices`; braces and capitals are fine.
    pub device: String,
    pub preset: String,
    /// A reminder for whoever reads the file; the tray does not use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What the tray remembers between runs. Rules per application join it in M4 step 5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayState {
    pub version: u32,
    /// Per endpoint, by its GUID (or `default`).
    pub devices: BTreeMap<String, DeviceState>,
    pub rules: Vec<Rule>,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            devices: BTreeMap::new(),
            rules: Vec::new(),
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
            device: "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into(),
            preset: "Vocal".into(),
            name: Some("HyperX".into()),
        });
        state.save(&path).unwrap();
        assert_eq!(TrayState::load(&path), state);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""version": 1"#), "{text}");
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
        assert_eq!(state.rules[0].name, None);
        assert!(!fs::read_to_string(&path).unwrap().contains("version"));
        let _ = fs::remove_dir_all(&dir);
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
}
