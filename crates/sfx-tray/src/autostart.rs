//! "Start with Windows": a value in `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! (D-52, D-59).

use std::io;
use std::path::Path;

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::core::PCWSTR;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "system-audio-fx";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn check(code: WIN32_ERROR) -> io::Result<()> {
    if code.0 == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code.0 as i32))
    }
}

/// An open registry key, closed when it goes out of scope.
struct Key(HKEY);

impl Key {
    fn open(
        path: &str,
        access: windows::Win32::System::Registry::REG_SAM_FLAGS,
    ) -> io::Result<Self> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: `path` is NUL-terminated and outlives the call; `key` is a valid out-pointer.
        check(unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                access,
                &mut key,
            )
        })?;
        Ok(Self(key))
    }

    fn create(path: &str) -> io::Result<Self> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: as in `open`; the class is null and the security attributes default.
        check(unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE | KEY_READ,
                None,
                &mut key,
                None,
            )
        })?;
        Ok(Self(key))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened by `open` or `create` and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// One value of the `Run` key (or of a key of a test).
#[derive(Debug, Clone)]
pub struct Autostart {
    key_path: String,
    value_name: String,
}

impl Autostart {
    /// The real one: `HKCU\...\Run`, value `system-audio-fx`.
    pub fn system() -> Self {
        Self::at(RUN_KEY, VALUE_NAME)
    }

    pub fn at(key_path: &str, value_name: &str) -> Self {
        Self {
            key_path: key_path.to_string(),
            value_name: value_name.to_string(),
        }
    }

    pub fn key_path(&self) -> &str {
        &self.key_path
    }

    pub fn value_name(&self) -> &str {
        &self.value_name
    }

    pub fn is_enabled(&self) -> bool {
        self.command().is_some()
    }

    /// The command line stored in the value, if there is one.
    pub fn command(&self) -> Option<String> {
        let key = Key::open(&self.key_path, KEY_READ).ok()?;
        let name = wide(&self.value_name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes = 0_u32;
        // SAFETY: a null buffer asks for the size; every pointer is valid for the call.
        check(unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut bytes),
            )
        })
        .ok()?;
        if kind != REG_SZ {
            return None;
        }
        let mut buffer = vec![0_u16; (bytes as usize).div_ceil(2)];
        // SAFETY: the buffer has room for `bytes` bytes.
        check(unsafe {
            RegQueryValueExW(
                key.0,
                PCWSTR(name.as_ptr()),
                None,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        })
        .ok()?;
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }

    /// Makes Windows start `exe` when the user signs in.
    pub fn enable(&self, exe: &Path) -> io::Result<()> {
        let key = Key::create(&self.key_path)?;
        let name = wide(&self.value_name);
        let command = wide(&format!("\"{}\"", exe.display()));
        let bytes: Vec<u8> = command.iter().flat_map(|c| c.to_le_bytes()).collect();
        // SAFETY: the key is open for writing; `name` is NUL-terminated; the data is a
        // NUL-terminated UTF-16 string, as REG_SZ wants.
        check(unsafe { RegSetValueExW(key.0, PCWSTR(name.as_ptr()), None, REG_SZ, Some(&bytes)) })
    }

    /// Removes the value; fine when it was not there.
    pub fn disable(&self) -> io::Result<()> {
        let Ok(key) = Key::open(&self.key_path, KEY_SET_VALUE) else {
            return Ok(());
        };
        let name = wide(&self.value_name);
        // SAFETY: the key is open for writing; `name` is NUL-terminated.
        match check(unsafe { RegDeleteValueW(key.0, PCWSTR(name.as_ptr())) }) {
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => Ok(()),
            other => other,
        }
    }
}

/// Removes a key a test made (and, with it, nothing else: the tests use keys of their own).
#[cfg(test)]
pub(crate) fn delete_key_for_tests(path: &str) {
    use windows::Win32::System::Registry::RegDeleteKeyW;
    let path = wide(path);
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// A key of its own under HKCU, removed when the test ends.
    struct TestKey(String);

    impl TestKey {
        fn new(tag: &str) -> Self {
            Self(format!(
                r"Software\system-audio-fx-tests\{}-{tag}",
                std::process::id()
            ))
        }

        fn autostart(&self) -> Autostart {
            Autostart::at(&self.0, "system-audio-fx")
        }
    }

    impl Drop for TestKey {
        fn drop(&mut self) {
            delete_key_for_tests(&self.0);
        }
    }

    #[test]
    fn it_is_off_until_it_is_turned_on() {
        let key = TestKey::new("off");
        assert!(!key.autostart().is_enabled());
        assert_eq!(key.autostart().command(), None);
    }

    #[test]
    fn turning_it_on_stores_the_quoted_path_of_the_program() {
        let key = TestKey::new("on");
        let autostart = key.autostart();
        autostart
            .enable(Path::new(r"C:\Program Files\sfx\sfx-tray.exe"))
            .unwrap();
        assert!(autostart.is_enabled());
        assert_eq!(
            autostart.command().as_deref(),
            Some(r#""C:\Program Files\sfx\sfx-tray.exe""#)
        );
    }

    #[test]
    fn turning_it_on_twice_keeps_the_newer_path() {
        let key = TestKey::new("twice");
        let autostart = key.autostart();
        autostart.enable(Path::new(r"C:\a\sfx-tray.exe")).unwrap();
        autostart.enable(Path::new(r"C:\b\sfx-tray.exe")).unwrap();
        assert_eq!(
            autostart.command().as_deref(),
            Some(r#""C:\b\sfx-tray.exe""#)
        );
    }

    #[test]
    fn turning_it_off_removes_the_value_and_is_fine_when_it_was_off() {
        let key = TestKey::new("disable");
        let autostart = key.autostart();
        autostart.disable().unwrap();
        autostart.enable(Path::new(r"C:\a\sfx-tray.exe")).unwrap();
        autostart.disable().unwrap();
        assert!(!autostart.is_enabled());
    }

    #[test]
    fn the_real_one_points_at_the_run_key() {
        let autostart = Autostart::system();
        assert_eq!(
            autostart.key_path(),
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        );
        assert_eq!(autostart.value_name(), "system-audio-fx");
    }
}
