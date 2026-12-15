//! Registers the APO on chosen devices and repairs it after driver updates (M5, D-63..D-65).
//!
//! Everything here is safe code that never touches Windows; the machine is reached through the
//! `System` trait.
//!
//! - `slot`: the three effect slots and the values our registration writes.
//! - `config`: `install.json`, the managed devices and the originals to put back.
//! - `system`: the `System` trait and `observe`, a picture of the machine.
//! - `plan`: `plan`, `Plan::limit` and `apply`: what to repair, and doing it.
//! - `device`: `add_device`, `remove_device` and `adopt_device`.
//! - `adopt`: finding a device's new endpoint after a driver update and following it (D-71).
//! - `limiter`: at most 3 repairs in 10 minutes per device, then a conflict.
//! - `restart`: when the audio service is restarted to apply a repair, and the limit on it (D-72).
//! - `fake`: an in-memory `System` for tests.
//! - `layout`: where the DLL and its source copy live under `Program Files`.
//! - `status`: `state\install-status.json`, what the service tells the tray.
//! - `checker`: one look of the service: read, observe, repair, write the status.
//! - `daemon`, `watcher`, `winservice`: the service loop, its waiting (`unsafe`) and the Windows
//!   service glue (Windows only).
//! - `report`: the text of `status`.
//! - `audio`, `setup`: stopping the audio service, folders and permissions (Windows only).
//! - `winsys`: the real `System` on the registry and the file system (Windows only).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod adopt;
#[cfg(windows)]
pub mod audio;
pub mod checker;
pub mod config;
#[cfg(windows)]
pub mod daemon;
pub mod device;
pub mod fake;
pub mod layout;
pub mod limiter;
pub mod plan;
pub mod report;
pub mod restart;
#[cfg(windows)]
pub mod setup;
pub mod slot;
pub mod status;
pub mod system;
#[cfg(windows)]
pub mod watcher;
#[cfg(windows)]
pub mod winservice;
#[cfg(windows)]
pub mod winsys;

pub use config::{ConfigError, Device, InstallConfig};
pub use device::{
    AddError, AddOptions, AdoptError, RemoveError, add_device, adopt_device, remove_device,
};
pub use limiter::RepairLimiter;
pub use plan::{Action, DeviceReport, FilesState, Outcome, Plan, Registration, apply, plan};
pub use slot::{Slot, SlotValues};
pub use system::{ClassState, DeviceObserved, DllState, Observed, System, SystemError, observe};
