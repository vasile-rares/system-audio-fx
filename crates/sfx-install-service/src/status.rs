//! `state\install-status.json`: what the service tells the tray (D-64).
//!
//! The service sits in session 0 and cannot show anything, so it writes how every managed device
//! stands and a counter, `events`, that grows whenever something worth a balloon changed. The
//! tray reads the file once a second and compares the counter with the last one it saw.

use serde::{Deserialize, Serialize};

use crate::plan::{Action, FilesState, Outcome, Plan, Registration};
use crate::slot::Slot;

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
    pub id: String,
    pub slot: Slot,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusFile {
    pub version: u32,
    /// Grows by one whenever a device or the files changed in a way worth telling.
    pub events: u64,
    /// Unix seconds of the last look; a stale one means the service is not running.
    pub updated: u64,
    pub files: FilesStatus,
    pub devices: Vec<DeviceStatus>,
}

impl StatusFile {
    /// The status after one look: `plan` is what was seen, `outcomes` what was done about it.
    pub fn build(
        previous: Option<&StatusFile>,
        plan: &Plan,
        outcomes: &[Outcome],
        now: u64,
    ) -> StatusFile {
        let devices: Vec<DeviceStatus> = plan
            .devices
            .iter()
            .map(|report| {
                let before = previous.and_then(|p| p.devices.iter().find(|d| d.id == report.id));
                let repair = outcomes
                    .iter()
                    .find(|o| matches!(&o.action, Action::SetSlot { id, .. } if *id == report.id));
                let mut repaired_at = before.and_then(|d| d.repaired_at);
                let (state, detail) = match (&report.registration, repair) {
                    (_, Some(Outcome { result: Ok(()), .. })) => {
                        repaired_at = Some(now);
                        (DeviceState::Repaired, None)
                    }
                    (_, Some(Outcome { result: Err(e), .. })) => {
                        (DeviceState::RepairFailed, Some(e.0.clone()))
                    }
                    (Registration::Ok, None) => (DeviceState::Ok, None),
                    // A repair is planned only together with an outcome; kept for completeness.
                    (Registration::NeedsRepair, None) => (DeviceState::RepairFailed, None),
                    (Registration::Missing, None) => (DeviceState::Missing, None),
                    (Registration::SlotTaken { holder }, None) => {
                        (DeviceState::SlotTaken, Some(holder.clone()))
                    }
                    (Registration::Conflict, None) => (DeviceState::Conflict, None),
                    (Registration::Unreadable(why), None) => {
                        (DeviceState::Unreadable, Some(why.clone()))
                    }
                };
                DeviceStatus {
                    id: report.id.clone(),
                    slot: report.slot,
                    state,
                    detail,
                    enhancements_off: report.enhancements_off,
                    repaired_at,
                }
            })
            .collect();

        let file_outcomes: Vec<&Outcome> = outcomes
            .iter()
            .filter(|o| !matches!(o.action, Action::SetSlot { .. }))
            .collect();
        let files = if plan.files == FilesState::Conflict {
            FilesStatus::Conflict
        } else if file_outcomes.iter().any(|o| o.result.is_err()) {
            FilesStatus::Failed
        } else if !file_outcomes.is_empty() {
            FilesStatus::Repaired
        } else {
            FilesStatus::Ok
        };

        let mut status = StatusFile {
            version: VERSION,
            events: previous.map_or(0, |p| p.events),
            updated: now,
            files,
            devices,
        };
        if previous.is_none_or(|p| p.files != status.files || p.devices != status.devices) {
            status.events += 1;
        }
        status
    }

    /// Everything but the clock: if this is the same, writing the file again tells nothing new.
    pub fn same_news(&self, other: &StatusFile) -> bool {
        self.events == other.events && self.files == other.files && self.devices == other.devices
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    pub fn parse(text: &str) -> Option<StatusFile> {
        serde_json::from_str::<StatusFile>(text)
            .ok()
            .filter(|s| s.version == VERSION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, InstallConfig, VERSION as CONFIG_VERSION};
    use crate::fake::FakeSystem;
    use crate::plan::{apply, plan};
    use crate::slot::SlotValues;
    use crate::system::{DllState, observe};

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const B: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

    fn config() -> InstallConfig {
        InstallConfig {
            version: CONFIG_VERSION,
            devices: [A, B]
                .iter()
                .map(|id| Device {
                    id: (*id).to_string(),
                    slot: Slot::Efx,
                    replace: false,
                    original: SlotValues::default(),
                })
                .collect(),
        }
    }

    fn machine() -> FakeSystem {
        let mut system = FakeSystem::default();
        for id in [A, B] {
            system
                .endpoint(id)
                .slots
                .insert(Slot::Efx, SlotValues::ours());
        }
        system
    }

    /// One look: plan, apply, status.
    fn look(system: &mut FakeSystem, previous: Option<&StatusFile>, now: u64) -> StatusFile {
        let config = config();
        let plan = plan(&config, &observe(system, &config).unwrap());
        let outcomes = apply(&plan, system);
        StatusFile::build(previous, &plan, &outcomes, now)
    }

    #[test]
    fn the_first_look_is_an_event_and_a_quiet_one_after_it_is_not() {
        let mut system = machine();
        let first = look(&mut system, None, 100);
        assert_eq!(first.events, 1);
        assert!(first.devices.iter().all(|d| d.state == DeviceState::Ok));
        assert_eq!(first.files, FilesStatus::Ok);

        let second = look(&mut system, Some(&first), 400);
        assert_eq!(second.events, 1);
        assert_eq!(second.updated, 400);
        assert!(second.same_news(&first));
    }

    #[test]
    fn a_repair_is_an_event_with_the_time_and_it_stays_after_the_state_is_ok_again() {
        let mut system = machine();
        let first = look(&mut system, None, 100);
        system.driver_update(A);

        let repaired = look(&mut system, Some(&first), 200);
        assert_eq!(repaired.events, 2);
        assert_eq!(repaired.devices[0].state, DeviceState::Repaired);
        assert_eq!(repaired.devices[0].repaired_at, Some(200));
        assert_eq!(repaired.devices[1].state, DeviceState::Ok);

        let after = look(&mut system, Some(&repaired), 500);
        assert_eq!(after.devices[0].state, DeviceState::Ok);
        assert_eq!(after.devices[0].repaired_at, Some(200));
        assert_eq!(after.events, 3);

        // A second repair later is a new event even though the state is "repaired" again.
        system.driver_update(A);
        let again = look(&mut system, Some(&after), 900);
        assert_eq!(again.devices[0].repaired_at, Some(900));
        assert_eq!(again.events, 4);
    }

    #[test]
    fn two_repairs_in_a_row_count_twice() {
        let mut system = machine();
        let first = look(&mut system, None, 100);
        system.driver_update(A);
        let one = look(&mut system, Some(&first), 200);
        system.driver_update(A);
        let two = look(&mut system, Some(&one), 230);
        assert_eq!(one.devices[0].state, DeviceState::Repaired);
        assert_eq!(two.devices[0].state, DeviceState::Repaired);
        assert_eq!(two.events, one.events + 1);
    }

    #[test]
    fn what_cannot_be_repaired_is_said() {
        let mut system = machine();
        system.driver_update(A);
        system.fail_writes = true;
        let status = look(&mut system, None, 100);
        assert_eq!(status.devices[0].state, DeviceState::RepairFailed);
        assert!(
            status.devices[0]
                .detail
                .as_deref()
                .unwrap()
                .contains("refused")
        );

        let mut system = machine();
        system.endpoints.remove(A);
        system.put_foreign(B, Slot::Efx, "{11111111-2222-3333-4444-555555555555}");
        let status = look(&mut system, None, 100);
        assert_eq!(status.devices[0].state, DeviceState::Missing);
        assert_eq!(status.devices[1].state, DeviceState::SlotTaken);
        assert!(status.devices[1].detail.is_some());
    }

    #[test]
    fn the_files_and_enhancements_are_reported_too() {
        let mut system = machine();
        system.dll = DllState::Missing;
        system.endpoint(B).enhancements_off = true;
        let status = look(&mut system, None, 100);
        assert_eq!(status.files, FilesStatus::Repaired);
        assert!(status.devices[1].enhancements_off);
        assert!(!status.devices[0].enhancements_off);

        let next = look(&mut system, Some(&status), 200);
        assert_eq!(next.files, FilesStatus::Ok);
        assert!(next.events > status.events);
    }

    #[test]
    fn json_round_trips_and_other_versions_are_ignored() {
        let mut system = machine();
        system.driver_update(A);
        let status = look(&mut system, None, 100);
        let text = status.to_json();
        assert!(text.contains("\"state\": \"repaired\""), "{text}");
        assert_eq!(StatusFile::parse(&text), Some(status.clone()));

        let other = text.replace("\"version\": 1", "\"version\": 9");
        assert_eq!(StatusFile::parse(&other), None);
        assert_eq!(StatusFile::parse("not json"), None);
    }
}
