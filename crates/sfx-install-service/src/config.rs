//! `install.json`: the devices the install service manages (D-63), with the originals it must
//! put back when a device is removed (D-65).

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sfx_ipc::files::write_atomic;
use sfx_ipc::install_status::Moved;
use sfx_ipc::paths::normalize_endpoint_id;

use crate::slot::{Slot, SlotValues};

/// The only format version there is.
pub const VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("install.json is not valid: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("install.json has version {0}; this program reads version 1")]
    Version(u32),
    #[error("device id {0:?} is not an endpoint GUID")]
    BadId(String),
    #[error("device {0} is listed twice")]
    Duplicate(String),
    #[error("cannot read or write install.json: {0}")]
    Io(#[from] io::Error),
}

/// What stays the same about a device when a driver update gives it a new endpoint GUID (D-71):
/// the adapter it hangs on and its name among that adapter's endpoints ("Speakers", "Headphones").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub adapter: String,
    pub name: String,
}

/// One managed device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// Endpoint GUID, lowercase, no braces.
    pub id: String,
    pub slot: Slot,
    /// Repairs may replace a foreign APO in the slot (set at `device add`, D-63).
    #[serde(default)]
    pub replace: bool,
    /// What the slot held before we took it; `device remove` puts it back.
    pub original: SlotValues,
    /// Filled in by `device add` or by the first look at the device; absent in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallConfig {
    pub version: u32,
    #[serde(default)]
    pub devices: Vec<Device>,
    /// Devices that were followed to a new endpoint, oldest first; the service copies the recent
    /// ones into the status file for the tray (D-71).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
}

/// How long a re-adoption is kept, for a tray that was not running when it happened.
const MOVED_KEEP_SECS: u64 = 7 * 24 * 3600;
const MOVED_KEEP_MAX: usize = 10;

impl Default for InstallConfig {
    fn default() -> Self {
        Self {
            version: VERSION,
            devices: Vec::new(),
            moved: Vec::new(),
        }
    }
}

impl InstallConfig {
    /// Parses and checks a file's text: the version, the GUIDs (so a name can never carry a path
    /// anywhere) and duplicates.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut config: Self = serde_json::from_str(text)?;
        if config.version != VERSION {
            return Err(ConfigError::Version(config.version));
        }
        for device in &mut config.devices {
            device.id = normalize_endpoint_id(&device.id)
                .ok_or_else(|| ConfigError::BadId(device.id.clone()))?;
        }
        for (i, device) in config.devices.iter().enumerate() {
            if config.devices[..i].iter().any(|d| d.id == device.id) {
                return Err(ConfigError::Duplicate(device.id.clone()));
            }
        }
        Ok(config)
    }

    pub fn to_json(&self) -> String {
        // A struct of strings, enums and options always serialises.
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// A missing file is an empty list: nothing is managed yet.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        Ok(write_atomic(path, &self.to_json())?)
    }

    /// Remembers a re-adoption and forgets the old ones. `now` is unix seconds.
    pub fn record_move(&mut self, from: &str, to: &str, now: u64) {
        self.moved.push(Moved {
            from: from.to_string(),
            to: to.to_string(),
            at: now,
        });
        self.prune_moved(now);
    }

    /// Drops re-adoptions older than a week and all but the last ten. `true` if it dropped any.
    pub fn prune_moved(&mut self, now: u64) -> bool {
        let before = self.moved.len();
        self.moved
            .retain(|m| now.saturating_sub(m.at) < MOVED_KEEP_SECS);
        if self.moved.len() > MOVED_KEEP_MAX {
            let extra = self.moved.len() - MOVED_KEEP_MAX;
            self.moved.drain(..extra);
        }
        self.moved.len() != before
    }

    pub fn device(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";

    fn device(id: &str) -> Device {
        Device {
            id: id.to_string(),
            slot: Slot::Efx,
            replace: false,
            original: SlotValues::default(),
            identity: None,
        }
    }

    #[test]
    fn a_config_survives_json() {
        let config = InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices: vec![Device {
                replace: true,
                original: SlotValues {
                    clsid: Some("{11111111-2222-3333-4444-555555555555}".into()),
                    modes: Some(vec!["{66666666-7777-8888-9999-000000000000}".into()]),
                },
                ..device(ID)
            }],
        };
        assert_eq!(InstallConfig::parse(&config.to_json()).unwrap(), config);
    }

    #[test]
    fn a_minimal_file_is_enough() {
        let config = InstallConfig::parse(r#"{"version": 1}"#).unwrap();
        assert!(config.devices.is_empty());
        let text = format!(
            r#"{{"version":1,"devices":[{{"id":"{{{ID}}}","slot":"mfx","original":{{"clsid":null,"modes":null}}}}]}}"#
        );
        let config = InstallConfig::parse(&text).unwrap();
        assert_eq!(config.devices[0].id, ID);
        assert!(!config.devices[0].replace);
        assert_eq!(config.devices[0].slot, Slot::Mfx);
    }

    #[test]
    fn another_version_is_refused() {
        assert!(matches!(
            InstallConfig::parse(r#"{"version": 2}"#),
            Err(ConfigError::Version(2))
        ));
    }

    #[test]
    fn an_id_that_is_not_a_guid_is_refused() {
        let text = r#"{"version":1,"devices":[{"id":"..\\x","slot":"efx","original":{"clsid":null,"modes":null}}]}"#;
        assert!(matches!(
            InstallConfig::parse(text),
            Err(ConfigError::BadId(_))
        ));
    }

    #[test]
    fn a_device_listed_twice_is_refused() {
        let config = InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices: vec![device(ID), device(&ID.to_uppercase())],
        };
        assert!(matches!(
            InstallConfig::parse(&config.to_json()),
            Err(ConfigError::Duplicate(_))
        ));
    }

    #[test]
    fn broken_json_is_an_error() {
        assert!(matches!(
            InstallConfig::parse("{"),
            Err(ConfigError::Parse(_))
        ));
    }

    #[test]
    fn a_missing_file_is_an_empty_list_and_save_then_load_round_trips() {
        let dir = std::env::temp_dir().join(format!("sfx-install-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("install.json");
        assert!(InstallConfig::load(&path).unwrap().devices.is_empty());

        let config = InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices: vec![device(ID)],
        };
        config.save(&path).unwrap();
        assert_eq!(InstallConfig::load(&path).unwrap(), config);
        let _ = fs::remove_dir_all(&dir);
    }
}
