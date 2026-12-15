//! What the planner needs to know about the machine, behind a trait.
//!
//! The real implementation (registry, files, `windows` crate, all the `unsafe`) comes in M5 step
//! 3; the tests use `fake::FakeSystem`. Like `SessionSource` and `DeviceSource` in the tray, the
//! point is that the decisions are made by code that never touches Windows (D-65).

use std::collections::BTreeMap;

use crate::config::{Identity, InstallConfig};
use crate::slot::{Slot, SlotValues};

/// A read or a write on the machine failed. The text is for the log and the status file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SystemError(pub String);

/// The state of one of our class registrations (the COM class, the APO description).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassState {
    Ok,
    Missing,
    /// There, but pointing somewhere else or with other values.
    Wrong,
}

/// The state of the installed DLL, compared with the source copy (D-65).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DllState {
    Ok,
    Missing,
    /// Present but not the same bytes as the source copy.
    Different,
}

/// Everything the install service reads from and writes to Windows. Endpoint IDs are the
/// lowercase GUIDs without braces that `sfx_ipc::paths::normalize_endpoint_id` returns.
pub trait System {
    /// The endpoint's key is in `MMDevices\Audio\Render`, plugged in or not.
    fn endpoint_exists(&self, id: &str) -> Result<bool, SystemError>;
    /// Every render endpoint key (plugged in or not), as lowercase GUIDs without braces.
    fn render_endpoints(&self) -> Result<Vec<String>, SystemError>;
    /// What identifies the hardware behind the endpoint across driver updates; `None` when
    /// Windows did not record an adapter for it (D-71).
    fn identity(&self, id: &str) -> Result<Option<Identity>, SystemError>;
    /// The two values of one slot of the endpoint's `FxProperties`.
    fn read_slot(&self, id: &str, slot: Slot) -> Result<SlotValues, SystemError>;
    /// Makes the slot hold exactly `values`: a `None` removes that value.
    fn write_slot(&mut self, id: &str, slot: Slot, values: &SlotValues) -> Result<(), SystemError>;
    /// "Audio enhancements" is switched off for the endpoint (D-66).
    fn enhancements_off(&self, id: &str) -> Result<bool, SystemError>;

    fn com_class(&self) -> Result<ClassState, SystemError>;
    fn write_com_class(&mut self) -> Result<(), SystemError>;
    fn apo_class(&self) -> Result<ClassState, SystemError>;
    fn write_apo_class(&mut self) -> Result<(), SystemError>;
    fn dll(&self) -> Result<DllState, SystemError>;
    /// Copies the source copy of the DLL over the installed one.
    fn restore_dll(&mut self) -> Result<(), SystemError>;
    /// Restarts the Windows Audio service, so that the graphs are built again and take what was
    /// repaired (D-66, D-72). The sound stops for a few seconds.
    fn restart_audio(&mut self) -> Result<(), SystemError>;
}

/// What one managed device looks like right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceObserved {
    /// The endpoint's key is gone (the driver made a new endpoint, or the device was removed).
    Missing,
    /// Reading it failed; the others are still looked at.
    Unreadable(String),
    Present {
        /// The slot that `install.json` says is ours.
        slot: SlotValues,
        enhancements_off: bool,
    },
}

/// A picture of the machine, taken through `System`, that `plan` decides on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub dll: DllState,
    pub com_class: ClassState,
    pub apo_class: ClassState,
    pub devices: BTreeMap<String, DeviceObserved>,
}

/// Reads the machine for every device of `config`. A failure on the DLL or the classes fails the
/// whole look (the service logs it and looks again later); a failure on one device only marks
/// that device.
pub fn observe(system: &impl System, config: &InstallConfig) -> Result<Observed, SystemError> {
    let devices = config
        .devices
        .iter()
        .map(|device| {
            let seen = observe_device(system, &device.id, device.slot)
                .unwrap_or_else(|e| DeviceObserved::Unreadable(e.0));
            (device.id.clone(), seen)
        })
        .collect();
    Ok(Observed {
        dll: system.dll()?,
        com_class: system.com_class()?,
        apo_class: system.apo_class()?,
        devices,
    })
}

fn observe_device(
    system: &impl System,
    id: &str,
    slot: Slot,
) -> Result<DeviceObserved, SystemError> {
    if !system.endpoint_exists(id)? {
        return Ok(DeviceObserved::Missing);
    }
    Ok(DeviceObserved::Present {
        slot: system.read_slot(id, slot)?,
        enhancements_off: system.enhancements_off(id)?,
    })
}
