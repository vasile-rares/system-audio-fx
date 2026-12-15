//! Builds `state\install-status.json` from what one look saw and did (D-64, D-69). The file's
//! types are in `sfx_ipc::install_status`, which the tray reads too; the building stays here,
//! because it needs `Plan` and `Outcome`. (An `impl StatusFile` could not be written in this crate
//! anyway: a type's own methods must be in the crate that defines it.)

pub use sfx_ipc::install_status::{
    DeviceState, DeviceStatus, FilesStatus, Moved, StatusFile, VERSION,
};

use crate::plan::{Action, FilesState, Outcome, Plan, Registration};

/// The status after one look: `plan` is what was seen, `outcomes` what was done about it, `moved`
/// the devices that were followed to a new endpoint (the whole recent list, not only this look's).
pub fn build(
    previous: Option<&StatusFile>,
    plan: &Plan,
    outcomes: &[Outcome],
    moved: &[Moved],
    audio_restarted: Option<u64>,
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
                slot: report.slot.to_string(),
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
        moved: moved.to_vec(),
        audio_restarted,
    };
    if previous.is_none_or(|p| {
        p.files != status.files
            || p.devices != status.devices
            || p.moved != status.moved
            || p.audio_restarted != status.audio_restarted
    }) {
        status.events += 1;
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, InstallConfig, VERSION as CONFIG_VERSION};
    use crate::fake::FakeSystem;
    use crate::plan::{apply, plan};
    use crate::slot::{Slot, SlotValues};
    use crate::system::{DllState, observe};

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const B: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

    fn config() -> InstallConfig {
        InstallConfig {
            version: CONFIG_VERSION,
            moved: Vec::new(),
            devices: [A, B]
                .iter()
                .map(|id| Device {
                    id: (*id).to_string(),
                    slot: Slot::Efx,
                    replace: false,
                    original: SlotValues::default(),
                    identity: None,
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
        build(previous, &plan, &outcomes, &[], None, now)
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
}
