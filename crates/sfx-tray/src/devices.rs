//! Which playback endpoints the tray manages, and which one Windows uses by default (D-49,
//! D-60). It only reads the registry and asks Windows; it never changes either.

use std::fmt::Debug;

use sfx_ipc::paths::{APO_CLSID, normalize_endpoint_id};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, WIN32_ERROR};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::core::{PCWSTR, PWSTR};

/// Where Windows keeps its playback endpoints; each subkey is one endpoint, named by its GUID.
const RENDER_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
/// The endpoint's friendly name, in its `Properties` subkey.
const NAME_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
/// `DEVICE_STATE_ACTIVE`: plugged in and enabled.
const STATE_ACTIVE: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The endpoint's GUID: lowercase, no braces (D-60).
    pub id: String,
    pub name: String,
}

/// Where the tray learns about devices. A trait so the tests can use a fixed list instead of the
/// machine's real registry (like an interface injected in C#).
pub trait DeviceSource: Send + Sync + Debug {
    /// The active endpoints that have our APO registered, sorted by name.
    fn managed(&self) -> Vec<Device>;
    /// The Windows default playback device, whether we manage it or not.
    fn default_id(&self) -> Option<String>;
}

/// The real machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemDevices;

impl DeviceSource for SystemDevices {
    fn managed(&self) -> Vec<Device> {
        scan(HKEY_LOCAL_MACHINE, RENDER_KEY)
    }

    fn default_id(&self) -> Option<String> {
        default_render_id()
    }
}

/// No devices at all: every command works on the shared default files, as before M4 step 4.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDevices;

impl DeviceSource for NoDevices {
    fn managed(&self) -> Vec<Device> {
        Vec::new()
    }

    fn default_id(&self) -> Option<String> {
        None
    }
}

/// A list given by hand, for tests.
#[derive(Debug, Clone, Default)]
pub struct FixedDevices {
    pub devices: Vec<Device>,
    pub default: Option<String>,
}

impl DeviceSource for FixedDevices {
    fn managed(&self) -> Vec<Device> {
        self.devices.clone()
    }

    fn default_id(&self) -> Option<String> {
        self.default.clone()
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An open registry key, closed when it goes out of scope.
struct Key(HKEY);

impl Key {
    fn open(parent: HKEY, path: &str) -> Option<Self> {
        let path = wide(path);
        let mut key = HKEY::default();
        // SAFETY: `path` is NUL-terminated and outlives the call; `key` is a valid out-pointer.
        let code =
            unsafe { RegOpenKeyExW(parent, PCWSTR(path.as_ptr()), None, KEY_READ, &mut key) };
        (code.0 == 0).then_some(Self(key))
    }

    /// The names of the subkeys.
    fn subkeys(&self) -> Vec<String> {
        let mut names = Vec::new();
        for index in 0.. {
            let mut buffer = [0_u16; 256];
            let mut length = buffer.len() as u32;
            // SAFETY: `buffer` holds `length` characters; the other pointers are optional.
            let code = unsafe {
                RegEnumKeyExW(
                    self.0,
                    index,
                    Some(PWSTR(buffer.as_mut_ptr())),
                    &mut length,
                    None,
                    None,
                    None,
                    None,
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code.0 == 0 {
                names.push(String::from_utf16_lossy(&buffer[..length as usize]));
            } else if index > 1024 {
                break;
            }
        }
        names
    }

    /// The text of every string value; values that are not text are left out.
    fn strings(&self) -> Vec<String> {
        let mut values = Vec::new();
        for index in 0.. {
            let mut name = [0_u16; 512];
            let mut name_length = name.len() as u32;
            let mut data = [0_u8; 1024];
            let mut data_length = data.len() as u32;
            let mut kind = 0_u32;
            // SAFETY: the buffers hold the lengths given; the pointers are valid for the call.
            let code = unsafe {
                RegEnumValueW(
                    self.0,
                    index,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut name_length,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_length),
                )
            };
            if code == ERROR_NO_MORE_ITEMS {
                break;
            }
            if code.0 == 0 && REG_VALUE_TYPE(kind) == REG_SZ {
                values.push(utf16_text(&data[..data_length as usize]));
            } else if index > 4096 {
                break;
            }
        }
        values
    }

    /// The value `name` as text, when it is a string.
    fn string(&self, name: &str) -> Option<String> {
        let bytes = self.read(name, REG_SZ)?;
        Some(utf16_text(&bytes))
    }

    fn dword(&self, name: &str) -> Option<u32> {
        let bytes = self.read(name, REG_DWORD)?;
        Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
    }

    fn read(&self, name: &str, wanted: REG_VALUE_TYPE) -> Option<Vec<u8>> {
        let name = wide(name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0_u32;
        // SAFETY: a null buffer asks for the size; every pointer is valid for the call.
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if code.0 != 0 || kind != wanted {
            return None;
        }
        let mut bytes = vec![0_u8; size as usize];
        // SAFETY: the buffer has room for `size` bytes.
        let code: WIN32_ERROR = unsafe {
            RegQueryValueExW(
                self.0,
                PCWSTR(name.as_ptr()),
                None,
                None,
                Some(bytes.as_mut_ptr()),
                Some(&mut size),
            )
        };
        (code.0 == 0).then(|| {
            bytes.truncate(size as usize);
            bytes
        })
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the key was opened by `open` and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// UTF-16 bytes up to the first NUL, as text.
fn utf16_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

/// The active endpoints under `root\path` that have our APO in any slot of their
/// `FxProperties`, sorted by name.
fn scan(root: HKEY, path: &str) -> Vec<Device> {
    let Some(render) = Key::open(root, path) else {
        return Vec::new();
    };
    let mut devices: Vec<Device> = render
        .subkeys()
        .into_iter()
        .filter_map(|key_name| {
            let id = normalize_endpoint_id(&key_name)?;
            let endpoint = Key::open(root, &format!(r"{path}\{key_name}"))?;
            if endpoint.dword("DeviceState")? != STATE_ACTIVE {
                return None;
            }
            let effects = Key::open(root, &format!(r"{path}\{key_name}\FxProperties"))?;
            let ours = effects.strings().iter().any(|text| {
                text.trim_matches(['{', '}'])
                    .eq_ignore_ascii_case(APO_CLSID)
            });
            if !ours {
                return None;
            }
            let name = Key::open(root, &format!(r"{path}\{key_name}\Properties"))
                .and_then(|properties| properties.string(NAME_VALUE))
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| id.clone());
            Some(Device { id, name })
        })
        .collect();
    devices.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    devices
}

/// The endpoint GUID inside a Windows device ID such as `{0.0.0.00000000}.{guid}`.
fn endpoint_from_device_id(device_id: &str) -> Option<String> {
    normalize_endpoint_id(device_id.rsplit('.').next()?)
}

/// Starts COM on this thread for as long as it lives, unless the thread already has it in
/// another mode (which is fine: the calls still work).
pub(crate) struct ComScope(bool);

impl ComScope {
    pub(crate) fn enter() -> Self {
        // SAFETY: no reserved argument; the result says whether this call must be undone.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self(result.is_ok())
    }
}

impl Drop for ComScope {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` of `enter`.
            unsafe { CoUninitialize() };
        }
    }
}

fn default_render_id() -> Option<String> {
    let _com = ComScope::enter();
    // SAFETY: the standard way to get the enumerator; COM is initialised on this thread.
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    // SAFETY: `enumerator` is a live interface.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }.ok()?;
    // SAFETY: the returned string is ours; it is copied, then freed with CoTaskMemFree.
    let text = unsafe {
        let id = device.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast_const().cast()));
        text?
    };
    endpoint_from_device_id(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE, RegCreateKeyExW,
        RegDeleteTreeW, RegSetValueExW,
    };

    const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
    const OTHER_APO: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}";

    /// A copy of the `MMDevices` layout under a key of its own in HKCU, removed afterwards.
    struct FakeRender {
        path: String,
    }

    impl FakeRender {
        fn new(name: &str) -> Self {
            let path = format!(
                r"Software\system-audio-fx-tests\devices-{}-{name}",
                std::process::id()
            );
            let render = Self { path };
            render.create(&render.path, &[]);
            render
        }

        fn create(&self, path: &str, values: &[(&str, Value)]) {
            let wide_path = wide(path);
            let mut key = HKEY::default();
            // SAFETY: valid NUL-terminated path and out-pointer; default security.
            let code = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(wide_path.as_ptr()),
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE | KEY_WRITE,
                    None,
                    &mut key,
                    None,
                )
            };
            assert_eq!(code.0, 0, "cannot create {path}");
            for (name, value) in values {
                let name = wide(name);
                let (kind, bytes): (REG_VALUE_TYPE, Vec<u8>) = match value {
                    Value::Text(text) => (
                        REG_SZ,
                        wide(text).iter().flat_map(|c| c.to_le_bytes()).collect(),
                    ),
                    Value::Number(number) => (REG_DWORD, number.to_le_bytes().to_vec()),
                };
                // SAFETY: the key is open for writing; the data matches its type.
                let code =
                    unsafe { RegSetValueExW(key, PCWSTR(name.as_ptr()), None, kind, Some(&bytes)) };
                assert_eq!(code.0, 0);
            }
            // SAFETY: opened above, closed once.
            let _ = unsafe { RegCloseKey(key) };
        }

        /// One endpoint: its state, the APO in some slot (if any) and its name.
        fn endpoint(&self, guid: &str, state: u32, apo: Option<&str>, name: &str) {
            let key = format!(r"{}\{{{guid}}}", self.path);
            self.create(&key, &[("DeviceState", Value::Number(state))]);
            let mut effects = vec![("{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5", Value::Number(0))];
            if let Some(apo) = apo {
                effects.push(("{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7", Value::Text(apo)));
            }
            self.create(&format!(r"{key}\FxProperties"), &effects);
            self.create(
                &format!(r"{key}\Properties"),
                &[(NAME_VALUE, Value::Text(name))],
            );
        }

        fn scan(&self) -> Vec<Device> {
            scan(HKEY_CURRENT_USER, &self.path)
        }
    }

    enum Value<'a> {
        Text(&'a str),
        Number(u32),
    }

    impl Drop for FakeRender {
        fn drop(&mut self) {
            let path = wide(&self.path);
            // SAFETY: a NUL-terminated key path under HKCU that only this test made.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
        }
    }

    fn ours() -> String {
        format!("{{{APO_CLSID}}}")
    }

    #[test]
    fn an_endpoint_with_our_apo_in_any_slot_is_managed() {
        let render = FakeRender::new("managed");
        render.endpoint(
            HYPERX,
            1,
            Some(&ours().to_ascii_uppercase()),
            "HyperX Cloud 2",
        );
        assert_eq!(
            render.scan(),
            [Device {
                id: HYPERX.into(),
                name: "HyperX Cloud 2".into()
            }]
        );
    }

    #[test]
    fn an_endpoint_with_another_apo_or_none_is_not() {
        let render = FakeRender::new("others");
        render.endpoint(HYPERX, 1, Some(OTHER_APO), "HyperX Cloud 2");
        render.endpoint(MONITOR, 1, None, "VG248");
        assert!(render.scan().is_empty());
    }

    #[test]
    fn an_endpoint_that_is_not_plugged_in_is_not_managed() {
        let render = FakeRender::new("inactive");
        render.endpoint(HYPERX, 4, Some(&ours()), "HyperX Cloud 2");
        assert!(render.scan().is_empty());
    }

    #[test]
    fn devices_come_sorted_by_name_and_a_missing_name_falls_back_to_the_id() {
        let render = FakeRender::new("sorted");
        render.endpoint(MONITOR, 1, Some(&ours()), "VG248");
        render.endpoint(HYPERX, 1, Some(&ours()), "HyperX Cloud 2");
        let names: Vec<_> = render.scan().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["HyperX Cloud 2", "VG248"]);

        let render = FakeRender::new("unnamed");
        render.endpoint(HYPERX, 1, Some(&ours()), "");
        assert_eq!(render.scan()[0].name, HYPERX);
    }

    #[test]
    fn a_key_that_is_not_a_guid_is_skipped() {
        let render = FakeRender::new("junk");
        render.create(&format!(r"{}\not-a-guid", render.path), &[]);
        assert!(render.scan().is_empty());
    }

    #[test]
    fn a_missing_render_key_is_no_devices() {
        assert!(
            scan(
                HKEY_CURRENT_USER,
                r"Software\system-audio-fx-tests\nothing-here"
            )
            .is_empty()
        );
    }

    #[test]
    fn the_endpoint_is_the_guid_at_the_end_of_a_device_id() {
        assert_eq!(
            endpoint_from_device_id(&format!("{{0.0.0.00000000}}.{{{}}}", HYPERX.to_uppercase())),
            Some(HYPERX.to_string())
        );
        assert_eq!(endpoint_from_device_id("{2}.\\\\?\\usb#global"), None);
        assert_eq!(endpoint_from_device_id(""), None);
    }

    #[test]
    fn the_real_machine_answers_without_failing() {
        // What it answers depends on the PC; the point is that asking never panics.
        let _ = SystemDevices.managed();
        let _ = SystemDevices.default_id();
    }
}
