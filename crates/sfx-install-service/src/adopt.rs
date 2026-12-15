//! Following a device to its new endpoint (D-71).
//!
//! A real driver update can delete the endpoint of a device and create a new one, with a new GUID,
//! for the same hardware. The service remembers each managed device's `Identity` (the adapter and
//! the name), so when an endpoint of ours is gone and exactly one endpoint that nobody manages has
//! the same identity, that one is the successor: the APO is registered there and the entry in
//! `install.json` is swapped. Settings that are filed under the GUID follow it.

use std::fs;
use std::io;
use std::path::Path;

use sfx_ipc::paths::normalize_endpoint_id;

use crate::config::InstallConfig;
use crate::device::{AdoptError, adopt_device};
use crate::slot::Slot;
use crate::system::{System, SystemError};

/// Gives every managed device that is still on the machine and has no identity yet the one
/// Windows records for it. `true` if `config` changed.
pub fn learn_identities(config: &mut InstallConfig, system: &impl System) -> bool {
    let mut changed = false;
    for device in config.devices.iter_mut().filter(|d| d.identity.is_none()) {
        // A failed read only means "try again at the next look".
        if system.endpoint_exists(&device.id).unwrap_or(false)
            && let Ok(Some(identity)) = system.identity(&device.id)
        {
            device.identity = Some(identity);
            changed = true;
        }
    }
    changed
}

/// `(old, new)` for every managed device whose endpoint is gone and that has exactly one
/// unmanaged endpoint with its identity. Two gone devices that point at the same new endpoint are
/// both left alone: it is not clear whose it is.
pub fn find_successors(
    config: &InstallConfig,
    system: &impl System,
) -> Result<Vec<(String, String)>, SystemError> {
    let mut gone = Vec::new();
    for device in &config.devices {
        if let Some(identity) = &device.identity
            && !system.endpoint_exists(&device.id)?
        {
            gone.push((&device.id, identity));
        }
    }
    if gone.is_empty() {
        return Ok(Vec::new());
    }

    let mut strangers = Vec::new();
    for id in system.render_endpoints()? {
        if config.device(&id).is_none()
            && let Some(identity) = system.identity(&id)?
        {
            strangers.push((id, identity));
        }
    }

    let matches: Vec<(String, Option<String>)> = gone
        .iter()
        .map(|(old, identity)| {
            let mut found = strangers.iter().filter(|(_, other)| other == *identity);
            let first = found.next().map(|(id, _)| id.clone());
            let only = if found.next().is_none() { first } else { None };
            ((*old).clone(), only)
        })
        .collect();
    Ok(matches
        .iter()
        .filter_map(|(old, new)| {
            let new = new.as_ref()?;
            let claims = matches
                .iter()
                .filter(|(_, other)| other.as_ref() == Some(new))
                .count();
            (claims == 1).then(|| (old.clone(), new.clone()))
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsMove {
    Moved,
    /// The old endpoint had no config file of its own.
    NothingToMove,
    /// The new endpoint already has one; it is not overwritten.
    NewHasItsOwn,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Followed {
    Done {
        from: String,
        to: String,
        slot: Slot,
        settings: SettingsMove,
    },
    Failed {
        from: String,
        to: String,
        why: String,
    },
}

/// The whole adoption of `to` in place of `from`: register, swap the entry, move the effect
/// settings and remember the move for the tray. `settings_dir` is the folder with the
/// `<guid>.json` files of the effects (`ProgramData\system-audio-fx\config`); `now` is unix seconds.
pub fn adopt(
    config: &mut InstallConfig,
    system: &mut impl System,
    settings_dir: &Path,
    from: &str,
    to: &str,
    now: u64,
) -> Result<(Slot, SettingsMove), AdoptError> {
    let slot = adopt_device(config, system, from, to)?;
    // The ids may have come with braces or capitals; the config holds the normal form.
    let from = normalize_endpoint_id(from).unwrap_or_else(|| from.to_string());
    let to = normalize_endpoint_id(to).unwrap_or_else(|| to.to_string());
    let settings = move_settings(settings_dir, &from, &to);
    config.record_move(&from, &to, now);
    Ok((slot, settings))
}

/// Follows every device that has a successor.
pub fn follow(
    config: &mut InstallConfig,
    system: &mut impl System,
    settings_dir: &Path,
    now: u64,
) -> Result<Vec<Followed>, SystemError> {
    let mut done = Vec::new();
    for (from, to) in find_successors(config, system)? {
        match adopt(config, system, settings_dir, &from, &to, now) {
            Ok((slot, settings)) => {
                done.push(Followed::Done {
                    from,
                    to,
                    slot,
                    settings,
                });
            }
            Err(e) => done.push(Followed::Failed {
                from,
                to,
                why: e.to_string(),
            }),
        }
    }
    Ok(done)
}

/// Renames `<from>.json` to `<to>.json` in `dir`, unless the new one exists.
pub fn move_settings(dir: &Path, from: &str, to: &str) -> SettingsMove {
    let old = dir.join(format!("{from}.json"));
    let new = dir.join(format!("{to}.json"));
    if !old.exists() {
        return SettingsMove::NothingToMove;
    }
    if new.exists() {
        return SettingsMove::NewHasItsOwn;
    }
    match fs::rename(&old, &new) {
        Ok(()) => SettingsMove::Moved,
        Err(e) if e.kind() == io::ErrorKind::NotFound => SettingsMove::NothingToMove,
        Err(e) => SettingsMove::Failed(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, VERSION};
    use crate::fake::FakeSystem;
    use crate::slot::SlotValues;

    const OLD: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const NEW: &str = "dfd03a1c-77cf-433c-beb7-d1432d5f06bb";
    const OTHER: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
    const USB: &str = r"{1}.USB\VID_0951&PID_16A4&MI_00\7&3321D09B&0&0000";
    const FOREIGN: &str = "{11111111-2222-3333-4444-555555555555}";

    fn managed(id: &str, replace: bool) -> Device {
        Device {
            id: id.to_string(),
            slot: Slot::Efx,
            replace,
            original: SlotValues::default(),
            identity: None,
        }
    }

    fn config(devices: Vec<Device>) -> InstallConfig {
        InstallConfig {
            version: VERSION,
            moved: Vec::new(),
            devices,
        }
    }

    /// The HyperX before the update: managed, with its identity learned.
    fn before() -> (InstallConfig, FakeSystem) {
        let mut system = FakeSystem::default().with_identity(OLD, USB, "HyperX Cloud 2");
        system
            .endpoint(OLD)
            .slots
            .insert(Slot::Efx, SlotValues::ours());
        let mut config = config(vec![managed(OLD, true)]);
        assert!(learn_identities(&mut config, &system));
        (config, system)
    }

    /// What the update did: the old endpoint is gone, a new one with a foreign APO is there.
    fn after_update(system: &mut FakeSystem) {
        system.endpoints.remove(OLD);
        system.endpoint(NEW).identity = Some(crate::config::Identity {
            adapter: USB.to_string(),
            name: "HyperX Cloud 2".to_string(),
        });
        system.put_foreign(NEW, Slot::Efx, FOREIGN);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("sfx-install-adopt-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn identities_are_learned_once_and_only_for_devices_that_are_there() {
        let mut system = FakeSystem::default().with_identity(OLD, USB, "HyperX Cloud 2");
        system.endpoint(OTHER);
        let mut config = config(vec![managed(OLD, false), managed(OTHER, false)]);
        assert!(learn_identities(&mut config, &system));
        assert_eq!(config.devices[0].identity.as_ref().unwrap().adapter, USB);
        assert!(config.devices[1].identity.is_none(), "no adapter recorded");
        assert!(!learn_identities(&mut config, &system), "nothing new");
    }

    #[test]
    fn the_successor_is_the_unmanaged_endpoint_with_the_same_identity() {
        let (config, mut system) = before();
        assert_eq!(find_successors(&config, &system).unwrap(), vec![]);
        after_update(&mut system);
        assert_eq!(
            find_successors(&config, &system).unwrap(),
            vec![(OLD.to_string(), NEW.to_string())]
        );
    }

    #[test]
    fn another_name_or_another_adapter_is_not_a_successor() {
        let (config, mut system) = before();
        system.endpoints.remove(OLD);
        system.endpoints.insert(NEW.into(), Default::default());
        system.endpoint(NEW).identity = Some(crate::config::Identity {
            adapter: USB.to_string(),
            name: "Headphones".to_string(),
        });
        system.endpoint(OTHER).identity = Some(crate::config::Identity {
            adapter: r"{1}.USB\VID_1234&PID_0001\x".to_string(),
            name: "HyperX Cloud 2".to_string(),
        });
        assert_eq!(find_successors(&config, &system).unwrap(), vec![]);
    }

    #[test]
    fn two_candidates_are_not_guessed_between() {
        let (config, mut system) = before();
        after_update(&mut system);
        system.endpoint(OTHER).identity = system.endpoint(NEW).identity.clone();
        assert_eq!(find_successors(&config, &system).unwrap(), vec![]);
    }

    #[test]
    fn a_managed_endpoint_is_never_somebody_elses_successor() {
        let (mut config, mut system) = before();
        after_update(&mut system);
        config.devices.push(managed(NEW, false));
        assert_eq!(find_successors(&config, &system).unwrap(), vec![]);
    }

    #[test]
    fn two_gone_devices_that_claim_one_endpoint_are_both_left_alone() {
        let (mut config, mut system) = before();
        let twin = "11111111-2222-3333-4444-555555555555";
        let mut second = managed(twin, false);
        second.identity = config.devices[0].identity.clone();
        config.devices.push(second);
        after_update(&mut system);
        assert_eq!(find_successors(&config, &system).unwrap(), vec![]);
    }

    #[test]
    fn following_registers_the_new_endpoint_and_swaps_the_entry() {
        let (mut config, mut system) = before();
        after_update(&mut system);
        let dir = scratch("follow");
        fs::write(dir.join(format!("{OLD}.json")), "{\"version\":1}").unwrap();

        let done = follow(&mut config, &mut system, &dir, 5000).unwrap();
        assert_eq!(
            done,
            vec![Followed::Done {
                from: OLD.into(),
                to: NEW.into(),
                slot: Slot::Efx,
                settings: SettingsMove::Moved,
            }]
        );
        assert!(system.read_slot(NEW, Slot::Efx).unwrap().is_registered());
        assert_eq!(config.devices.len(), 1);
        let device = &config.devices[0];
        assert_eq!(device.id, NEW);
        assert!(device.replace, "the choice made at `device add` is kept");
        assert_eq!(
            device.original.clsid.as_deref(),
            Some(FOREIGN),
            "remove puts back what the new endpoint held"
        );
        assert_eq!(device.identity.as_ref().unwrap().adapter, USB);
        assert!(!dir.join(format!("{OLD}.json")).exists());
        assert!(dir.join(format!("{NEW}.json")).exists());
        assert_eq!(
            follow(&mut config, &mut system, &dir, 5000).unwrap(),
            vec![]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_foreign_apo_without_replace_is_reported_and_nothing_changes() {
        let (mut config, mut system) = before();
        config.devices[0].replace = false;
        after_update(&mut system);
        let dir = scratch("taken");
        let done = follow(&mut config, &mut system, &dir, 5000).unwrap();
        assert!(
            matches!(&done[..], [Followed::Failed { to, .. }] if to == NEW),
            "{done:?}"
        );
        assert_eq!(config.devices[0].id, OLD, "the entry waits");
        assert!(system.writes.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_are_not_overwritten_and_a_missing_file_is_fine() {
        let dir = scratch("settings");
        assert_eq!(move_settings(&dir, OLD, NEW), SettingsMove::NothingToMove);
        fs::write(dir.join(format!("{OLD}.json")), "old").unwrap();
        fs::write(dir.join(format!("{NEW}.json")), "new").unwrap();
        assert_eq!(move_settings(&dir, OLD, NEW), SettingsMove::NewHasItsOwn);
        assert_eq!(
            fs::read_to_string(dir.join(format!("{NEW}.json"))).unwrap(),
            "new"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_endpoint_that_already_carries_our_apo_is_taken_over_with_the_old_original() {
        let (mut config, mut system) = before();
        config.devices[0].original = SlotValues {
            clsid: Some(FOREIGN.into()),
            modes: None,
        };
        after_update(&mut system);
        system
            .endpoint(NEW)
            .slots
            .insert(Slot::Efx, SlotValues::ours());
        let dir = scratch("ours");
        let done = follow(&mut config, &mut system, &dir, 5000).unwrap();
        assert!(matches!(&done[..], [Followed::Done { .. }]), "{done:?}");
        assert!(system.writes.is_empty(), "nothing to write");
        assert_eq!(config.devices[0].id, NEW);
        assert_eq!(config.devices[0].original.clsid.as_deref(), Some(FOREIGN));
        let _ = fs::remove_dir_all(dir);
    }
}
