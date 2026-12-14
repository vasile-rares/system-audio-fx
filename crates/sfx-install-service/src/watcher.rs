//! The waiting of the service: a stop event, a registry change notification and a timeout.
//!
//! This is the `unsafe` part of the crate, small on purpose: two kernel objects (an event and a
//! notification on a registry key) and one `WaitForMultipleObjects`. Everything it decides is
//! given back as a `Wake`.

use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Registry::{
    HKEY, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RegNotifyChangeKeyValue,
};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use winreg::RegKey;

fn io_error(e: windows::core::Error) -> io::Error {
    io::Error::other(e.to_string())
}

/// A kernel event that starts unset, set by `set` and reset by the wait that sees it.
#[derive(Debug)]
pub struct Event(HANDLE);

// SAFETY: a kernel event handle may be used and closed from any thread; the Windows service
// control handler sets the stop event from a thread of its own.
unsafe impl Send for Event {}
// SAFETY: see above; `SetEvent` and the waits are thread-safe.
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no security attributes and no name; the handle is closed in `Drop`.
        unsafe { CreateEventW(None, false, false, None) }
            .map(Self)
            .map_err(io_error)
    }

    pub fn set(&self) {
        // SAFETY: the handle is valid until `Drop`.
        let _ = unsafe { SetEvent(self.0) };
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateEventW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// "Something under this registry key changed", re-armed by `arm` before every look.
#[derive(Debug)]
pub struct RegistryWatch {
    key: RegKey,
    event: Event,
}

impl RegistryWatch {
    /// `key` must have been opened with `KEY_NOTIFY`.
    pub fn new(key: RegKey) -> io::Result<Self> {
        let watch = Self {
            key,
            event: Event::new()?,
        };
        watch.arm()?;
        Ok(watch)
    }

    /// Asks Windows to set the event at the next change of the key or of anything below it. A
    /// notification fires once, so this is called again after every wake.
    pub fn arm(&self) -> io::Result<()> {
        let key = HKEY(self.key.raw_handle());
        // SAFETY: `key` stays open as long as `self`; the event handle is valid until `Drop`.
        let error = unsafe {
            RegNotifyChangeKeyValue(
                key,
                true,
                REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET,
                Some(self.event.0),
                true,
            )
        };
        if error.is_ok() {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(error.0 as i32))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Stop,
    Registry,
    Timeout,
}

/// Waits for the stop event, the registry change (if there is a watch) or `timeout_ms`.
pub fn wait(stop: &Event, watch: Option<&RegistryWatch>, timeout_ms: u32) -> Wake {
    let mut handles = vec![stop.0];
    if let Some(watch) = watch {
        handles.push(watch.event.0);
    }
    // SAFETY: both handles are valid for the whole call.
    let result = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
    if result == WAIT_TIMEOUT {
        return Wake::Timeout;
    }
    match result.0.checked_sub(WAIT_OBJECT_0.0) {
        Some(0) => Wake::Stop,
        Some(1) => Wake::Registry,
        // A failed wait (an abandoned or invalid handle): behave like a timeout, so the next
        // look still happens and the loop cannot spin on the error.
        _ => Wake::Timeout,
    }
}

/// Sleeps `ms` unless the stop event comes first; `true` means stop.
pub fn sleep_or_stop(stop: &Event, ms: u32) -> bool {
    // SAFETY: the handle is valid for the whole call.
    let result = unsafe { WaitForSingleObject(stop.0, ms) };
    result == WAIT_OBJECT_0
}

#[cfg(test)]
mod tests {
    use super::*;
    use winreg::enums::{HKEY_CURRENT_USER, KEY_NOTIFY};

    #[test]
    fn a_set_event_is_seen_as_stop_and_nothing_is_a_timeout() {
        let stop = Event::new().unwrap();
        assert_eq!(wait(&stop, None, 10), Wake::Timeout);
        stop.set();
        assert_eq!(wait(&stop, None, 1000), Wake::Stop);
        // The event resets itself once a wait has seen it.
        assert_eq!(wait(&stop, None, 10), Wake::Timeout);
        stop.set();
        assert!(sleep_or_stop(&stop, 1000));
        assert!(!sleep_or_stop(&stop, 10));
    }

    #[test]
    fn a_change_below_the_key_wakes_the_wait_once_and_arm_listens_again() {
        let name = format!(r"Software\sfx-install-tests\watch-{}", std::process::id());
        let root = RegKey::predef(HKEY_CURRENT_USER);
        let (top, _) = root.create_subkey(&name).unwrap();
        let watched = root.open_subkey_with_flags(&name, KEY_NOTIFY).unwrap();
        let watch = RegistryWatch::new(watched).unwrap();
        let stop = Event::new().unwrap();

        assert_eq!(wait(&stop, Some(&watch), 50), Wake::Timeout);
        let (child, _) = top.create_subkey("child").unwrap();
        child.set_value("x", &1u32).unwrap();
        assert_eq!(wait(&stop, Some(&watch), 2000), Wake::Registry);
        assert_eq!(wait(&stop, Some(&watch), 50), Wake::Timeout);

        watch.arm().unwrap();
        child.set_value("x", &2u32).unwrap();
        assert_eq!(wait(&stop, Some(&watch), 2000), Wake::Registry);

        stop.set();
        assert_eq!(wait(&stop, Some(&watch), 2000), Wake::Stop);
        let _ = root.delete_subkey_all(&name);
    }
}
