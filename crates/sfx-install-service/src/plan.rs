//! What to do about what `observe` saw: a pure function, then the actions run through `System`.

use crate::config::InstallConfig;
use crate::limiter::RepairLimiter;
use crate::slot::{Slot, SlotValues};
use crate::system::{ClassState, DeviceObserved, DllState, Observed, System, SystemError};

/// One write the service makes. Files and classes come first, then the slots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    RestoreDll,
    WriteComClass,
    WriteApoClass,
    SetSlot { id: String, slot: Slot },
}

/// How a managed device's registration stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    Ok,
    /// Lost or incomplete; the plan has a `SetSlot` for it.
    NeedsRepair,
    /// The endpoint is not in the registry any more.
    Missing,
    /// Another APO holds our slot and `replace` was not chosen: left alone.
    SlotTaken {
        holder: String,
    },
    /// Repaired too often too lately (the limiter); left alone for now.
    Conflict,
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceReport {
    pub id: String,
    pub slot: Slot,
    pub registration: Registration,
    /// "Audio enhancements" is off: nothing will run, whatever the registration says (D-66).
    pub enhancements_off: bool,
}

/// The DLL and the two class registrations, together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesState {
    Ok,
    NeedsRepair,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub devices: Vec<DeviceReport>,
    pub files: FilesState,
}

/// The limiter key of the DLL and the classes; no endpoint GUID can look like it.
const FILES_KEY: &str = "files";

/// Compares what `config` wants with what `observed` shows. Never writes; never refuses a
/// repair by itself (`Plan::limit` does that).
pub fn plan(config: &InstallConfig, observed: &Observed) -> Plan {
    let mut actions = Vec::new();
    if observed.dll != DllState::Ok {
        actions.push(Action::RestoreDll);
    }
    if observed.com_class != ClassState::Ok {
        actions.push(Action::WriteComClass);
    }
    if observed.apo_class != ClassState::Ok {
        actions.push(Action::WriteApoClass);
    }
    let files = if actions.is_empty() {
        FilesState::Ok
    } else {
        FilesState::NeedsRepair
    };

    let devices = config
        .devices
        .iter()
        .map(|device| {
            let seen = observed.devices.get(&device.id);
            let (registration, enhancements_off) = match seen {
                None => (Registration::Unreadable("not looked at".to_string()), false),
                Some(DeviceObserved::Missing) => (Registration::Missing, false),
                Some(DeviceObserved::Unreadable(why)) => {
                    (Registration::Unreadable(why.clone()), false)
                }
                Some(DeviceObserved::Present {
                    slot,
                    enhancements_off,
                }) => (judge_slot(slot, device.replace), *enhancements_off),
            };
            if registration == Registration::NeedsRepair {
                actions.push(Action::SetSlot {
                    id: device.id.clone(),
                    slot: device.slot,
                });
            }
            DeviceReport {
                id: device.id.clone(),
                slot: device.slot,
                registration,
                enhancements_off,
            }
        })
        .collect();

    Plan {
        actions,
        devices,
        files,
    }
}

fn judge_slot(slot: &SlotValues, replace: bool) -> Registration {
    if slot.is_registered() {
        Registration::Ok
    } else if slot.is_free() || slot.holds_our_apo() || replace {
        Registration::NeedsRepair
    } else {
        Registration::SlotTaken {
            holder: slot.clsid.clone().unwrap_or_default(),
        }
    }
}

impl Plan {
    /// Asks the limiter for every repair; a refused one leaves the plan and shows as `Conflict`
    /// (D-64). `now` is in seconds, any origin.
    pub fn limit(&mut self, limiter: &mut RepairLimiter, now: u64) {
        if self.files == FilesState::NeedsRepair && !limiter.allow(FILES_KEY, now) {
            self.files = FilesState::Conflict;
            self.actions.retain(|a| {
                !matches!(
                    a,
                    Action::RestoreDll | Action::WriteComClass | Action::WriteApoClass
                )
            });
        }
        for report in &mut self.devices {
            if report.registration == Registration::NeedsRepair && !limiter.allow(&report.id, now) {
                report.registration = Registration::Conflict;
                self.actions
                    .retain(|a| !matches!(a, Action::SetSlot { id, .. } if *id == report.id));
            }
        }
    }
}

/// What happened to one action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub action: Action,
    pub result: Result<(), SystemError>,
}

/// Runs the actions in order. A failed one does not stop the rest: the next look tries again.
pub fn apply(plan: &Plan, system: &mut impl System) -> Vec<Outcome> {
    plan.actions
        .iter()
        .map(|action| {
            let result = match action {
                Action::RestoreDll => system.restore_dll(),
                Action::WriteComClass => system.write_com_class(),
                Action::WriteApoClass => system.write_apo_class(),
                Action::SetSlot { id, slot } => system.write_slot(id, *slot, &SlotValues::ours()),
            };
            Outcome {
                action: action.clone(),
                result,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, VERSION};
    use crate::fake::FakeSystem;
    use crate::limiter::RETRY_SECS;
    use crate::system::observe;

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const B: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
    const FOREIGN: &str = "{11111111-2222-3333-4444-555555555555}";

    fn config(devices: &[(&str, Slot, bool)]) -> InstallConfig {
        InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices: devices
                .iter()
                .map(|(id, slot, replace)| Device {
                    id: (*id).to_string(),
                    slot: *slot,
                    replace: *replace,
                    original: SlotValues::default(),
                    identity: None,
                })
                .collect(),
        }
    }

    /// A machine where our APO is registered on the given endpoints, in EFX.
    fn healthy(ids: &[&str]) -> FakeSystem {
        let mut system = FakeSystem::default();
        for id in ids {
            system
                .endpoint(id)
                .slots
                .insert(Slot::Efx, SlotValues::ours());
        }
        system
    }

    fn plan_for(config: &InstallConfig, system: &FakeSystem) -> Plan {
        plan(config, &observe(system, config).unwrap())
    }

    #[test]
    fn a_healthy_machine_needs_nothing() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let plan = plan_for(&config, &healthy(&[A, B]));
        assert!(plan.actions.is_empty());
        assert_eq!(plan.files, FilesState::Ok);
        assert!(
            plan.devices
                .iter()
                .all(|d| d.registration == Registration::Ok)
        );
    }

    #[test]
    fn a_driver_update_gets_a_set_slot_for_that_device_only() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let mut system = healthy(&[A, B]);
        system.driver_update(A);
        let plan = plan_for(&config, &system);
        assert_eq!(
            plan.actions,
            [Action::SetSlot {
                id: A.into(),
                slot: Slot::Efx
            }]
        );
        assert_eq!(plan.devices[0].registration, Registration::NeedsRepair);
        assert_eq!(plan.devices[1].registration, Registration::Ok);
    }

    #[test]
    fn our_class_without_the_modes_is_repaired_too() {
        let config = config(&[(A, Slot::Efx, false)]);
        let mut system = healthy(&[A]);
        system.endpoint(A).slots.get_mut(&Slot::Efx).unwrap().modes = None;
        assert_eq!(
            plan_for(&config, &system).devices[0].registration,
            Registration::NeedsRepair
        );
    }

    #[test]
    fn a_foreign_apo_in_our_slot_is_left_alone_without_replace() {
        let config = config(&[(A, Slot::Efx, false)]);
        let mut system = healthy(&[A]);
        system.put_foreign(A, Slot::Efx, FOREIGN);
        let plan = plan_for(&config, &system);
        assert!(plan.actions.is_empty());
        assert_eq!(
            plan.devices[0].registration,
            Registration::SlotTaken {
                holder: FOREIGN.into()
            }
        );
    }

    #[test]
    fn a_foreign_apo_in_our_slot_is_replaced_again_when_replace_was_chosen() {
        let config = config(&[(A, Slot::Efx, true)]);
        let mut system = healthy(&[A]);
        system.put_foreign(A, Slot::Efx, FOREIGN);
        let plan = plan_for(&config, &system);
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.devices[0].registration, Registration::NeedsRepair);
    }

    #[test]
    fn a_vanished_endpoint_is_missing_and_the_others_are_still_checked() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let mut system = healthy(&[B]);
        system.driver_update(B);
        let plan = plan_for(&config, &system);
        assert_eq!(plan.devices[0].registration, Registration::Missing);
        assert_eq!(plan.devices[1].registration, Registration::NeedsRepair);
        assert_eq!(plan.actions.len(), 1);
    }

    #[test]
    fn enhancements_off_is_reported_next_to_a_fine_registration() {
        let config = config(&[(A, Slot::Efx, false)]);
        let mut system = healthy(&[A]);
        system.endpoint(A).enhancements_off = true;
        let plan = plan_for(&config, &system);
        assert!(plan.actions.is_empty());
        assert_eq!(plan.devices[0].registration, Registration::Ok);
        assert!(plan.devices[0].enhancements_off);
    }

    #[test]
    fn a_lost_dll_or_class_comes_first_in_the_actions() {
        let config = config(&[(A, Slot::Efx, false)]);
        let mut system = healthy(&[A]);
        system.driver_update(A);
        system.dll = DllState::Different;
        system.com_class = ClassState::Wrong;
        system.apo_class = ClassState::Missing;
        let plan = plan_for(&config, &system);
        assert_eq!(plan.files, FilesState::NeedsRepair);
        assert_eq!(
            &plan.actions[..3],
            [
                Action::RestoreDll,
                Action::WriteComClass,
                Action::WriteApoClass
            ]
        );
        assert!(matches!(plan.actions[3], Action::SetSlot { .. }));
    }

    #[test]
    fn apply_repairs_and_a_second_look_is_clean() {
        let config = config(&[(A, Slot::Efx, false)]);
        let mut system = healthy(&[A]);
        system.driver_update(A);
        system.dll = DllState::Missing;

        let outcomes = apply(&plan_for(&config, &system), &mut system);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        let again = plan_for(&config, &system);
        assert!(again.actions.is_empty());
        assert_eq!(again.devices[0].registration, Registration::Ok);
    }

    #[test]
    fn a_failed_write_does_not_stop_the_others_and_shows_up_again() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let mut system = healthy(&[A, B]);
        system.driver_update(A);
        system.driver_update(B);
        let plan = plan_for(&config, &system);

        system.fail_writes = true;
        let outcomes = apply(&plan, &mut system);
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| o.result.is_err()));
        assert_eq!(plan_for(&config, &system).actions.len(), 2);
    }

    #[test]
    fn the_limiter_turns_the_fourth_repair_into_a_conflict_and_removes_its_action() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let mut system = healthy(&[A, B]);
        let mut limiter = RepairLimiter::new();

        for t in 0..3 {
            system.driver_update(A);
            let mut plan = plan_for(&config, &system);
            plan.limit(&mut limiter, t * 30);
            assert_eq!(plan.actions.len(), 1, "repair {t}");
            apply(&plan, &mut system);
        }
        system.driver_update(A);
        system.driver_update(B);
        let mut plan = plan_for(&config, &system);
        plan.limit(&mut limiter, 100);
        assert_eq!(plan.devices[0].registration, Registration::Conflict);
        assert_eq!(plan.devices[1].registration, Registration::NeedsRepair);
        assert_eq!(
            plan.actions,
            [Action::SetSlot {
                id: B.into(),
                slot: Slot::Efx
            }]
        );

        let mut plan = plan_for(&config, &system);
        plan.limit(&mut limiter, 100 + RETRY_SECS);
        assert_eq!(plan.devices[0].registration, Registration::NeedsRepair);
    }

    #[test]
    fn the_dll_and_the_classes_are_limited_together() {
        let config = config(&[]);
        let mut system = FakeSystem::default();
        let mut limiter = RepairLimiter::new();
        for t in 0..3 {
            system.dll = DllState::Missing;
            let mut plan = plan_for(&config, &system);
            plan.limit(&mut limiter, t);
            assert_eq!(plan.actions, [Action::RestoreDll]);
            apply(&plan, &mut system);
        }
        system.dll = DllState::Missing;
        let mut plan = plan_for(&config, &system);
        plan.limit(&mut limiter, 10);
        assert_eq!(plan.files, FilesState::Conflict);
        assert!(plan.actions.is_empty());
    }

    #[test]
    fn a_device_read_error_marks_only_that_device() {
        let config = config(&[(A, Slot::Efx, false), (B, Slot::Efx, false)]);
        let mut observed = observe(&healthy(&[A, B]), &config).unwrap();
        observed
            .devices
            .insert(A.into(), DeviceObserved::Unreadable("access denied".into()));
        let plan = plan(&config, &observed);
        assert_eq!(
            plan.devices[0].registration,
            Registration::Unreadable("access denied".into())
        );
        assert_eq!(plan.devices[1].registration, Registration::Ok);
        assert!(plan.actions.is_empty());
    }
}
