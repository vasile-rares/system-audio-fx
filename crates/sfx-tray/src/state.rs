//! `tray.json`: the tray's own settings (D-58).

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::files::write_atomic;

pub const STATE_VERSION: u32 = 1;

/// What the tray remembers between runs. Rules per device and per application join it in
/// M4 steps 4 and 5.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrayState {
    pub version: u32,
    /// The last preset applied (it counts as current only while `config.json` still equals it).
    pub current_preset: Option<String>,
}

impl Default for TrayState {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            current_preset: None,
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
        assert_eq!(state.current_preset, None);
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
        let state = TrayState {
            current_preset: Some("Bass boost".into()),
            ..TrayState::default()
        };
        state.save(&path).unwrap();
        assert_eq!(TrayState::load(&path), state);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""version": 1"#), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }
}
