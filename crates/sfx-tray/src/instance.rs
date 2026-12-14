//! One tray per user session: a named mutex (D-52).

use std::io;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::PCWSTR;

/// The name the tray takes: `Local\` is per logon session, which is where the icon lives.
pub const TRAY_MUTEX: &str = r"Local\system-audio-fx-tray";

/// Holds the mutex for as long as it lives.
#[derive(Debug)]
pub struct SingleInstance(HANDLE);

impl SingleInstance {
    /// `Some` for the first caller, `None` when another process already holds `name`.
    pub fn acquire(name: &str) -> io::Result<Option<Self>> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call.
        let handle = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) }
            .map_err(io::Error::other)?;
        // SAFETY: read right after the call that may have set it, on the same thread.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle was just created and is closed once.
            let _ = unsafe { CloseHandle(handle) };
            return Ok(None);
        }
        Ok(Some(Self(handle)))
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: the handle came from `CreateMutexW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(tag: &str) -> String {
        format!(r"Local\sfx-tray-test-{}-{tag}", std::process::id())
    }

    #[test]
    fn the_first_gets_the_instance_and_the_second_does_not() {
        let name = name("twice");
        let first = SingleInstance::acquire(&name).unwrap();
        assert!(first.is_some());
        assert!(SingleInstance::acquire(&name).unwrap().is_none());
    }

    #[test]
    fn after_the_first_is_gone_another_can_start() {
        let name = name("again");
        drop(SingleInstance::acquire(&name).unwrap());
        assert!(SingleInstance::acquire(&name).unwrap().is_some());
    }

    #[test]
    fn different_names_do_not_get_in_each_others_way() {
        let (a, b) = (name("a"), name("b"));
        let _first = SingleInstance::acquire(&a).unwrap();
        assert!(SingleInstance::acquire(&b).unwrap().is_some());
    }
}
