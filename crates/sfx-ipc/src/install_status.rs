//! `state\install-status.json`: what the install service tells the tray (D-64, D-69).
//!
//! The service sits in session 0 and cannot show anything, so it writes how every managed device
//! stands and a counter, `events`, that grows whenever something worth a balloon changed. The
//! tray reads the file once a second. The types live here, in the crate both sides know; the
//! service builds them (`sfx-install-service::status`), the tray turns changes into balloons.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilesStatus {
    Ok,
    /// The DLL or a class registration was put back during this look.
    Repaired,
    /// Putting it back failed; the next look tries again.
    Failed,
    /// Repaired too often: left alone for now (D-64).
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    Ok,
    /// The slot was put back during this look.
    Repaired,
    /// The endpoint is not in the registry (the driver made a new one?).
    Missing,
    /// Another APO holds our slot and `replace` was not chosen.
    SlotTaken,
    Conflict,
    RepairFailed,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    /// Endpoint GUID, lowercase, no braces.
    pub id: String,
    /// `efx`, `mfx` or `sfx`.
    pub slot: String,
    pub state: DeviceState,
    /// The holder of the slot, or the error, depending on `state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// "Audio enhancements" is off: nothing runs, whatever the registration says (D-66).
    pub enhancements_off: bool,
    /// Unix seconds of the last repair of this device, kept after the state is `ok` again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repaired_at: Option<u64>,
}

/// A device that got a new endpoint GUID (a driver update made a new endpoint for the same
/// hardware) and was taken over by the service. The tray moves its own per-device settings from
/// `from` to `to`; doing it twice is harmless, so the service keeps the entry for a while (D-71).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Unix seconds.
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusFile {
    pub version: u32,
    /// Grows by one whenever a device or the files changed in a way worth telling.
    pub events: u64,
    /// Unix seconds of the last look; a stale one means the service is not running.
    pub updated: u64,
    pub files: FilesStatus,
    pub devices: Vec<DeviceStatus>,
    /// Recent re-adoptions, oldest first (older than a week are dropped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
    /// Unix seconds of the last time the service restarted the Windows Audio service to apply a
    /// repair (D-72); the sound stopped for a few seconds then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_restarted: Option<u64>,
}

impl StatusFile {
    /// Everything but the clock: if this is the same, writing the file again tells nothing new.
    pub fn same_news(&self, other: &StatusFile) -> bool {
        self.events == other.events
            && self.files == other.files
            && self.devices == other.devices
            && self.moved == other.moved
            && self.audio_restarted == other.audio_restarted
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// `None` for text that is not a status file of this version (a half-written file cannot
    /// happen, the service writes atomically, but a newer version can).
    pub fn parse(text: &str) -> Option<StatusFile> {
        serde_json::from_str::<StatusFile>(text)
            .ok()
            .filter(|s| s.version == VERSION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> StatusFile {
        StatusFile {
            version: VERSION,
            events: 3,
            updated: 100,
            files: FilesStatus::Ok,
            devices: vec![DeviceStatus {
                id: "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into(),
                slot: "efx".into(),
                state: DeviceState::Repaired,
                detail: None,
                enhancements_off: false,
                repaired_at: Some(90),
            }],
            moved: Vec::new(),
            audio_restarted: None,
        }
    }

    #[test]
    fn json_round_trips_and_other_versions_are_ignored() {
        let status = sample();
        let text = status.to_json();
        assert!(text.contains("\"state\": \"repaired\""), "{text}");
        assert_eq!(StatusFile::parse(&text), Some(status));

        let other = text.replace("\"version\": 1", "\"version\": 9");
        assert_eq!(StatusFile::parse(&other), None);
        assert_eq!(StatusFile::parse("not json"), None);
    }

    #[test]
    fn the_clock_alone_is_not_news() {
        let a = sample();
        let mut b = sample();
        b.updated = 999;
        assert!(a.same_news(&b));
        b.events += 1;
        assert!(!a.same_news(&b));
        let mut c = sample();
        c.audio_restarted = Some(95);
        assert!(!a.same_news(&c));
    }
}
