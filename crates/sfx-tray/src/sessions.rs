//! Which programs are playing sound on an endpoint right now (D-51, D-61): the WASAPI audio
//! sessions of the endpoint, as exe file names. It only reads; it never touches a session.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Debug;
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::core::{Interface, PCWSTR, PWSTR};

use crate::apprules::app_key;
use crate::devices::ComScope;

/// Where the tray learns which programs play on an endpoint. A trait, so the tests can say it
/// without a sound card.
pub trait SessionSource: Send + Sync + Debug {
    /// The exe file names (lowercase, no folder) of the programs that are playing on this
    /// endpoint now: an Active audio session, not the system sounds. An Inactive session does
    /// not count: Discord keeps one open after the call ends (D-61).
    fn apps_on(&self, endpoint: &str) -> Vec<String>;
}

/// Nobody plays anything: app rules never apply.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSessions;

impl SessionSource for NoSessions {
    fn apps_on(&self, _endpoint: &str) -> Vec<String> {
        Vec::new()
    }
}

/// Sessions that a test (or a caller) sets by hand: which programs play on which endpoint.
#[derive(Debug, Default)]
pub struct FixedSessions {
    playing: Mutex<HashMap<String, Vec<String>>>,
}

impl FixedSessions {
    /// Says which programs play on the endpoint from now on.
    pub fn set(&self, endpoint: &str, apps: &[&str]) {
        let apps = apps.iter().map(|app| app_key(app)).collect();
        if let Ok(mut playing) = self.playing.lock() {
            playing.insert(endpoint.to_string(), apps);
        }
    }
}

impl SessionSource for FixedSessions {
    fn apps_on(&self, endpoint: &str) -> Vec<String> {
        self.playing
            .lock()
            .ok()
            .and_then(|playing| playing.get(endpoint).cloned())
            .unwrap_or_default()
    }
}

/// The real machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemSessions;

impl SessionSource for SystemSessions {
    fn apps_on(&self, endpoint: &str) -> Vec<String> {
        sessions_of(endpoint).unwrap_or_default()
    }
}

/// The device ID Windows wants for a render endpoint, from its GUID.
fn device_id(endpoint: &str) -> Vec<u16> {
    format!("{{0.0.0.00000000}}.{{{endpoint}}}")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn sessions_of(endpoint: &str) -> Option<Vec<String>> {
    let _com = ComScope::enter();
    let id = device_id(endpoint);
    // SAFETY: the standard way to reach a device's session manager; COM is initialised on this
    // thread, `id` is NUL-terminated and outlives the call, and every interface is released when
    // it goes out of scope.
    let sessions = unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDevice(PCWSTR(id.as_ptr())).ok()?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None).ok()?;
        manager.GetSessionEnumerator().ok()?
    };
    // SAFETY: `sessions` is a live interface and `index` stays below its count.
    let count = unsafe { sessions.GetCount() }.ok()?;
    let mut apps = BTreeSet::new();
    for index in 0..count {
        // SAFETY: as above; the control is a live interface for this iteration.
        let Ok(control) = (unsafe { sessions.GetSession(index) }) else {
            continue;
        };
        // SAFETY: both calls are on live interfaces and read only.
        let (state, process) = unsafe {
            let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                continue;
            };
            // `IsSystemSoundsSession` says S_OK for the system sounds and S_FALSE for the rest.
            if control2.IsSystemSoundsSession().0 == 0 {
                continue;
            }
            (control.GetState(), control2.GetProcessId())
        };
        if !state.is_ok_and(|state| state == AudioSessionStateActive) {
            continue;
        }
        if let Ok(process) = process
            && process != 0
            && let Some(name) = exe_name(process)
        {
            apps.insert(name);
        }
    }
    Some(apps.into_iter().collect())
}

/// The exe file name of a process, lowercase; `None` when Windows does not let us ask (a
/// protected process) or the process is gone.
fn exe_name(process: u32) -> Option<String> {
    // SAFETY: the handle is closed below whatever the query says; the buffer holds `length`
    // characters and `length` is updated to what was written.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut buffer = [0_u16; 1024];
        let mut length = buffer.len() as u32;
        let queried = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        queried.ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        let name = Path::new(&path).file_name()?.to_str()?;
        Some(app_key(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_device_id_is_the_one_windows_uses_for_a_render_endpoint() {
        let id = device_id("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7");
        let text = String::from_utf16(&id[..id.len() - 1]).unwrap();
        assert_eq!(
            text,
            "{0.0.0.00000000}.{c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7}"
        );
        assert_eq!(id.last(), Some(&0));
    }

    #[test]
    fn the_real_machine_answers_without_failing() {
        // What it finds depends on what is playing; asking must work, also for an endpoint that
        // is not there.
        let _ = SystemSessions.apps_on("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7");
        assert!(
            SystemSessions
                .apps_on("11111111-2222-3333-4444-555555555555")
                .is_empty()
        );
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_name() {
        assert_eq!(exe_name(u32::MAX - 1), None);
    }

    #[test]
    fn this_test_program_has_a_name_in_lowercase() {
        let name = exe_name(std::process::id()).unwrap();
        assert!(name.ends_with(".exe"), "{name}");
        assert_eq!(name, name.to_ascii_lowercase());
    }
}
