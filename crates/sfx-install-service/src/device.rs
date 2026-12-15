//! `device add` and `device remove`: the two operations that change what is managed (D-63, D-65).
//!
//! Both write to the machine first and to the list second, so a failed write leaves `config`
//! untouched; the caller saves `config` afterwards.

use sfx_ipc::paths::normalize_endpoint_id;

use crate::config::{Device, InstallConfig};
use crate::slot::{Slot, SlotValues};
use crate::system::{System, SystemError};

#[derive(Debug, Clone, Copy, Default)]
pub struct AddOptions {
    /// Use this slot instead of the rule's choice.
    pub slot: Option<Slot>,
    /// Take the slot even if another APO is in it, and repeat that at every repair.
    pub replace: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AddError {
    #[error("{0:?} is not an endpoint GUID")]
    BadId(String),
    #[error("no render endpoint {0} in the registry")]
    NoSuchEndpoint(String),
    #[error("{0} is already managed")]
    AlreadyManaged(String),
    #[error(
        "our APO is already registered in the {0} slot of this endpoint (not by this program?): remove that value first"
    )]
    AlreadyRegistered(Slot),
    #[error("the {slot} slot already holds {holder}; add --replace to put ours there")]
    SlotTaken { slot: Slot, holder: String },
    #[error(
        "no free slot (efx, mfx and sfx all hold another APO); name one with --slot and add --replace"
    )]
    NoFreeSlot,
    #[error(transparent)]
    System(#[from] SystemError),
}

/// Registers the APO on a device and adds it to `config`. Returns the slot used.
pub fn add_device(
    config: &mut InstallConfig,
    system: &mut impl System,
    id: &str,
    options: AddOptions,
) -> Result<Slot, AddError> {
    let id = normalize_endpoint_id(id).ok_or_else(|| AddError::BadId(id.to_string()))?;
    if config.device(&id).is_some() {
        return Err(AddError::AlreadyManaged(id));
    }
    if !system.endpoint_exists(&id)? {
        return Err(AddError::NoSuchEndpoint(id));
    }

    let mut slots = Vec::new();
    for slot in Slot::PREFERENCE {
        slots.push((slot, system.read_slot(&id, slot)?));
    }
    let slot = choose_slot(&slots, options)?;
    let original = slots
        .into_iter()
        .find_map(|(s, values)| (s == slot).then_some(values))
        .unwrap_or_default();

    let identity = system.identity(&id)?;
    system.write_slot(&id, slot, &SlotValues::ours())?;
    config.devices.push(Device {
        id,
        slot,
        replace: options.replace,
        original,
        identity,
    });
    Ok(slot)
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdoptError {
    #[error("{0} is not managed")]
    NotManaged(String),
    #[error(transparent)]
    Add(#[from] AddError),
    #[error(transparent)]
    System(#[from] SystemError),
}

/// A driver update gave the hardware of a managed device a new endpoint (D-71): registers the APO
/// on `new` in the same slot and with the same `replace` as `old` had, and swaps the entry of
/// `old` for it. The saved original is the one the new endpoint held, because that is what
/// `device remove` must put back there; only if the new endpoint already carries our APO in the
/// slot (a half-finished earlier try) is the old original kept. `config` is untouched on error.
pub fn adopt_device(
    config: &mut InstallConfig,
    system: &mut impl System,
    old: &str,
    new: &str,
) -> Result<Slot, AdoptError> {
    let old = normalize_endpoint_id(old).ok_or_else(|| AddError::BadId(old.to_string()))?;
    let new = normalize_endpoint_id(new).ok_or_else(|| AddError::BadId(new.to_string()))?;
    let before = config
        .device(&old)
        .cloned()
        .ok_or_else(|| AdoptError::NotManaged(old.clone()))?;
    if !system.endpoint_exists(&new)? {
        return Err(AddError::NoSuchEndpoint(new).into());
    }

    if system.read_slot(&new, before.slot)?.holds_our_apo() {
        if config.device(&new).is_some() {
            return Err(AddError::AlreadyManaged(new).into());
        }
        let identity = system.identity(&new)?.or(before.identity.clone());
        config.devices.push(Device {
            id: new,
            identity,
            ..before.clone()
        });
    } else {
        let options = AddOptions {
            slot: Some(before.slot),
            replace: before.replace,
        };
        add_device(config, system, &new, options)?;
    }
    config.devices.retain(|d| d.id != old);
    Ok(before.slot)
}

/// The rule of D-63: EFX if empty, else the first free of MFX and SFX; `--slot` overrides it.
/// A foreign APO is only taken with `replace`.
fn choose_slot(slots: &[(Slot, SlotValues)], options: AddOptions) -> Result<Slot, AddError> {
    if let Some((slot, _)) = slots.iter().find(|(_, values)| values.holds_our_apo()) {
        return Err(AddError::AlreadyRegistered(*slot));
    }
    match options.slot {
        Some(wanted) => {
            let values = slots
                .iter()
                .find_map(|(s, values)| (*s == wanted).then_some(values))
                .cloned()
                .unwrap_or_default();
            if values.is_free() || options.replace {
                Ok(wanted)
            } else {
                Err(AddError::SlotTaken {
                    slot: wanted,
                    holder: values.clsid.unwrap_or_default(),
                })
            }
        }
        None => slots
            .iter()
            .find_map(|(slot, values)| values.is_free().then_some(*slot))
            .ok_or(AddError::NoFreeSlot),
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RemoveError {
    #[error("{0:?} is not an endpoint GUID")]
    BadId(String),
    #[error("{0} is not managed")]
    NotManaged(String),
    #[error(transparent)]
    System(#[from] SystemError),
}

/// Puts the saved original back (only while the slot still holds our APO: if somebody else took
/// it meanwhile, it is theirs) and takes the device off `config`. `true` when it put one back.
pub fn remove_device(
    config: &mut InstallConfig,
    system: &mut impl System,
    id: &str,
) -> Result<bool, RemoveError> {
    let id = normalize_endpoint_id(id).ok_or_else(|| RemoveError::BadId(id.to_string()))?;
    let device = config
        .device(&id)
        .cloned()
        .ok_or_else(|| RemoveError::NotManaged(id.clone()))?;

    let mut restored = false;
    if system.endpoint_exists(&id)? && system.read_slot(&id, device.slot)?.holds_our_apo() {
        system.write_slot(&id, device.slot, &device.original)?;
        restored = true;
    }
    config.devices.retain(|d| d.id != id);
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeSystem;

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const FOREIGN: &str = "{11111111-2222-3333-4444-555555555555}";

    fn machine() -> FakeSystem {
        FakeSystem::default().with_endpoint(A)
    }

    #[test]
    fn an_empty_endpoint_gets_efx_and_the_list_remembers_it() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        let slot = add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        assert_eq!(slot, Slot::Efx);
        assert!(system.read_slot(A, Slot::Efx).unwrap().is_registered());
        let device = config.device(A).unwrap();
        assert_eq!(device.slot, Slot::Efx);
        assert_eq!(device.original, SlotValues::default());
        assert!(!device.replace);
    }

    #[test]
    fn the_id_may_come_with_braces_and_capitals() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        add_device(
            &mut config,
            &mut system,
            "{C9E83F64-F4FB-4F1D-BD20-5F7B69587FC7}",
            AddOptions::default(),
        )
        .unwrap();
        assert!(config.device(A).is_some());
    }

    #[test]
    fn a_taken_efx_makes_the_rule_choose_mfx_then_sfx() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        system.put_foreign(A, Slot::Efx, FOREIGN);
        let slot = add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        assert_eq!(slot, Slot::Mfx);
        assert_eq!(
            system.read_slot(A, Slot::Efx).unwrap().clsid.as_deref(),
            Some(FOREIGN)
        );

        let (mut config, mut system) = (InstallConfig::default(), machine());
        system.put_foreign(A, Slot::Efx, FOREIGN);
        system.put_foreign(A, Slot::Mfx, FOREIGN);
        let slot = add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        assert_eq!(slot, Slot::Sfx);
    }

    #[test]
    fn with_every_slot_taken_the_rule_refuses_even_with_replace() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        for slot in Slot::PREFERENCE {
            system.put_foreign(A, slot, FOREIGN);
        }
        for replace in [false, true] {
            let options = AddOptions {
                replace,
                ..AddOptions::default()
            };
            assert_eq!(
                add_device(&mut config, &mut system, A, options),
                Err(AddError::NoFreeSlot)
            );
        }
        assert!(config.devices.is_empty());
        assert!(system.writes.is_empty());
    }

    #[test]
    fn a_named_slot_that_is_taken_needs_replace_and_keeps_the_original() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        system.put_foreign(A, Slot::Mfx, FOREIGN);
        let named = AddOptions {
            slot: Some(Slot::Mfx),
            replace: false,
        };
        assert_eq!(
            add_device(&mut config, &mut system, A, named),
            Err(AddError::SlotTaken {
                slot: Slot::Mfx,
                holder: FOREIGN.into()
            })
        );

        let slot = add_device(
            &mut config,
            &mut system,
            A,
            AddOptions {
                replace: true,
                ..named
            },
        )
        .unwrap();
        assert_eq!(slot, Slot::Mfx);
        let device = config.device(A).unwrap();
        assert!(device.replace);
        assert_eq!(device.original.clsid.as_deref(), Some(FOREIGN));
    }

    #[test]
    fn a_named_free_slot_is_used_even_if_efx_is_free_too() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        let options = AddOptions {
            slot: Some(Slot::Sfx),
            replace: false,
        };
        assert_eq!(
            add_device(&mut config, &mut system, A, options),
            Ok(Slot::Sfx)
        );
    }

    #[test]
    fn nothing_is_written_for_a_bad_id_a_missing_endpoint_or_a_second_add() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        assert!(matches!(
            add_device(&mut config, &mut system, "default", AddOptions::default()),
            Err(AddError::BadId(_))
        ));
        assert!(matches!(
            add_device(
                &mut config,
                &mut system,
                "00000000-0000-0000-0000-000000000000",
                AddOptions::default()
            ),
            Err(AddError::NoSuchEndpoint(_))
        ));
        add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        let writes = system.writes.len();
        assert!(matches!(
            add_device(&mut config, &mut system, A, AddOptions::default()),
            Err(AddError::AlreadyManaged(_))
        ));
        assert_eq!(system.writes.len(), writes);
    }

    #[test]
    fn an_endpoint_registered_by_the_old_scripts_is_refused() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        system
            .endpoint(A)
            .slots
            .insert(Slot::Efx, SlotValues::ours());
        assert_eq!(
            add_device(&mut config, &mut system, A, AddOptions::default()),
            Err(AddError::AlreadyRegistered(Slot::Efx))
        );
        assert!(config.devices.is_empty());
    }

    #[test]
    fn a_failed_write_leaves_the_list_as_it_was() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        system.fail_writes = true;
        assert!(matches!(
            add_device(&mut config, &mut system, A, AddOptions::default()),
            Err(AddError::System(_))
        ));
        assert!(config.devices.is_empty());
    }

    #[test]
    fn remove_puts_the_original_back() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        system.put_foreign(A, Slot::Efx, FOREIGN);
        let options = AddOptions {
            slot: Some(Slot::Efx),
            replace: true,
        };
        add_device(&mut config, &mut system, A, options).unwrap();
        assert_eq!(remove_device(&mut config, &mut system, A), Ok(true));
        assert_eq!(
            system.read_slot(A, Slot::Efx).unwrap().clsid.as_deref(),
            Some(FOREIGN)
        );
        assert!(config.devices.is_empty());
    }

    #[test]
    fn remove_clears_a_slot_that_was_empty_before() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        assert_eq!(remove_device(&mut config, &mut system, A), Ok(true));
        assert!(system.read_slot(A, Slot::Efx).unwrap().is_free());
    }

    #[test]
    fn remove_leaves_a_slot_that_somebody_else_took_meanwhile() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        system.put_foreign(A, Slot::Efx, FOREIGN);
        assert_eq!(remove_device(&mut config, &mut system, A), Ok(false));
        assert_eq!(
            system.read_slot(A, Slot::Efx).unwrap().clsid.as_deref(),
            Some(FOREIGN)
        );
        assert!(config.devices.is_empty());
    }

    #[test]
    fn remove_of_a_vanished_endpoint_only_forgets_it() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        add_device(&mut config, &mut system, A, AddOptions::default()).unwrap();
        system.endpoints.clear();
        assert_eq!(remove_device(&mut config, &mut system, A), Ok(false));
        assert!(config.devices.is_empty());
    }

    #[test]
    fn remove_of_an_unmanaged_device_is_an_error() {
        let (mut config, mut system) = (InstallConfig::default(), machine());
        assert!(matches!(
            remove_device(&mut config, &mut system, A),
            Err(RemoveError::NotManaged(_))
        ));
        assert!(matches!(
            remove_device(&mut config, &mut system, "x"),
            Err(RemoveError::BadId(_))
        ));
    }
}
