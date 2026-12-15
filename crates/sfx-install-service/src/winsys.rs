//! The real `System`: the registry through `winreg` and the DLL through `std::fs`.
//!
//! No `unsafe` here: `winreg` keeps it inside. The registry root is a parameter, so the tests run
//! the same code against a scratch key under `HKEY_CURRENT_USER`, with no administrator rights.

use std::fs;
use std::io;
use std::path::Path;

use winreg::RegKey;
use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_NOTIFY, KEY_QUERY_VALUE, KEY_READ, KEY_SET_VALUE};

use crate::config::Identity;
use crate::layout::Layout;
use crate::slot::{APO_CLSID, Slot, SlotValues};
use crate::system::{ClassState, DllState, System, SystemError};

const RENDER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Render";
const CLASSES: &str = r"SOFTWARE\Classes";

/// `PKEY_AudioEndpoint_Disable_SysFx`-like switch, found in D-66: a DWORD in `FxProperties` that
/// exists (as 1) only while "Audio enhancements" is off.
const ENHANCEMENTS_OFF_VALUE: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";
const NAME_VALUE: &str = "{a45c254e-df1c-4efd-8020-67d146a850e0},2";
/// The device instance of the adapter behind an endpoint (`{1}.USB\VID_..&PID_..\...`); it is
/// the same for every endpoint of one adapter and survives a driver update (D-71).
const ADAPTER_VALUE: &str = "{b3f8fa53-0004-438e-9003-51a46e139bfc},2";

const APO_NAME: &str = "System Audio FX";
const APO_COPYRIGHT: &str = "System Audio FX contributors";
/// `IAudioProcessingObject`, the one interface the APO description lists.
const IID_APO: &str = "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";
/// In place + same sample rate + same sample size: `REGISTRATION_FLAGS` in `sfx-apo`'s `com.rs`.
const APO_FLAGS: u32 = 13;

/// One render endpoint, for `device list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointInfo {
    /// Lowercase GUID, no braces.
    pub id: String,
    /// `DeviceState` 1 is "active" (plugged in and enabled).
    pub active: bool,
    pub name: String,
}

#[derive(Debug)]
pub struct WindowsSystem {
    root: RegKey,
    prefix: String,
    layout: Layout,
}

impl WindowsSystem {
    /// The real machine: `HKEY_LOCAL_MACHINE` and the `Program Files` layout.
    pub fn machine() -> Self {
        Self {
            root: RegKey::predef(HKEY_LOCAL_MACHINE),
            prefix: String::new(),
            layout: Layout::system(),
        }
    }

    /// Everything below `prefix` (for example `Software\scratch\`) of `root` stands in for
    /// `HKLM\`; for tests.
    pub fn under(root: RegKey, prefix: &str, layout: Layout) -> Self {
        Self {
            root,
            prefix: prefix.to_string(),
            layout,
        }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    fn render_path(&self) -> String {
        format!("{}{RENDER}", self.prefix)
    }

    fn endpoint_path(&self, id: &str) -> String {
        format!("{}\\{{{id}}}", self.render_path())
    }

    fn fx_path(&self, id: &str) -> String {
        format!("{}\\FxProperties", self.endpoint_path(id))
    }

    fn com_path(&self) -> String {
        format!("{}{CLASSES}\\CLSID\\{APO_CLSID}", self.prefix)
    }

    fn apo_path(&self) -> String {
        format!(
            "{}{CLASSES}\\AudioEngine\\AudioProcessingObjects\\{APO_CLSID}",
            self.prefix
        )
    }

    /// `FxProperties` opened to read; `None` if the endpoint has none.
    fn open_fx(&self, id: &str) -> Result<Option<RegKey>, SystemError> {
        match self.root.open_subkey_with_flags(self.fx_path(id), KEY_READ) {
            Ok(key) => Ok(Some(key)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(error("open FxProperties", &e)),
        }
    }

    /// The `Render` key opened for change notifications (the service watches its whole subtree).
    pub fn render_key_for_watch(&self) -> io::Result<RegKey> {
        self.root
            .open_subkey_with_flags(self.render_path(), KEY_NOTIFY)
    }

    /// The `reg.exe` form of an endpoint's `FxProperties` key, for the backup export. Only for the
    /// real machine.
    pub fn fx_key_for_export(id: &str) -> String {
        format!(r"HKLM\{RENDER}\{{{id}}}\FxProperties")
    }

    /// The friendly name an APO registered under `AudioProcessingObjects`, if it has one.
    pub fn apo_name(&self, clsid: &str) -> Option<String> {
        let path = format!(
            "{}{CLASSES}\\AudioEngine\\AudioProcessingObjects\\{clsid}",
            self.prefix
        );
        let key = self.root.open_subkey_with_flags(path, KEY_READ).ok()?;
        key.get_value::<String, _>("FriendlyName").ok()
    }

    /// Removes the COM class and the APO description; nothing happens if they are not there.
    pub fn remove_classes(&mut self) -> Result<(), SystemError> {
        for path in [self.com_path(), self.apo_path()] {
            optional(
                self.root.delete_subkey_all(path),
                "delete a class registration",
            )?;
        }
        Ok(())
    }

    /// Every render endpoint in the registry, plugged in or not.
    pub fn endpoints(&self) -> Result<Vec<EndpointInfo>, SystemError> {
        let render = match self
            .root
            .open_subkey_with_flags(self.render_path(), KEY_READ)
        {
            Ok(key) => key,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error("open the render endpoints", &e)),
        };
        let mut found = Vec::new();
        for name in render.enum_keys().flatten() {
            let Some(id) = sfx_ipc::paths::normalize_endpoint_id(&name) else {
                continue;
            };
            let Ok(key) = render.open_subkey_with_flags(&name, KEY_READ) else {
                continue;
            };
            let state: u32 = key.get_value("DeviceState").unwrap_or(0);
            let device_name = key
                .open_subkey_with_flags("Properties", KEY_READ)
                .and_then(|properties| properties.get_value::<String, _>(NAME_VALUE))
                .unwrap_or_default();
            found.push(EndpointInfo {
                id,
                active: state == 1,
                name: device_name,
            });
        }
        Ok(found)
    }
}

fn error(what: &str, e: &io::Error) -> SystemError {
    SystemError(format!("{what}: {e}"))
}

/// `Ok(None)` for "not there", an error for anything else (a value of the wrong type, no access).
fn optional<T>(result: io::Result<T>, what: &str) -> Result<Option<T>, SystemError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(error(what, &e)),
    }
}

fn delete_value(key: &RegKey, name: &str) -> Result<(), SystemError> {
    optional(key.delete_value(name), "delete a value").map(|_| ())
}

impl System for WindowsSystem {
    fn endpoint_exists(&self, id: &str) -> Result<bool, SystemError> {
        let opened = self
            .root
            .open_subkey_with_flags(self.endpoint_path(id), KEY_QUERY_VALUE);
        Ok(optional(opened, "open the endpoint")?.is_some())
    }

    fn render_endpoints(&self) -> Result<Vec<String>, SystemError> {
        let render = match self
            .root
            .open_subkey_with_flags(self.render_path(), KEY_READ)
        {
            Ok(key) => key,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error("open the render endpoints", &e)),
        };
        Ok(render
            .enum_keys()
            .flatten()
            .filter_map(|name| sfx_ipc::paths::normalize_endpoint_id(&name))
            .collect())
    }

    fn identity(&self, id: &str) -> Result<Option<Identity>, SystemError> {
        let path = format!("{}\\Properties", self.endpoint_path(id));
        let Some(properties) = optional(
            self.root.open_subkey_with_flags(path, KEY_QUERY_VALUE),
            "open the endpoint's properties",
        )?
        else {
            return Ok(None);
        };
        let text = |name: &str| -> Result<Option<String>, SystemError> {
            optional(properties.get_value::<String, _>(name), "read a property")
        };
        let Some(adapter) = text(ADAPTER_VALUE)? else {
            return Ok(None);
        };
        Ok(Some(Identity {
            adapter,
            name: text(NAME_VALUE)?.unwrap_or_default(),
        }))
    }

    fn read_slot(&self, id: &str, slot: Slot) -> Result<SlotValues, SystemError> {
        let Some(fx) = self.open_fx(id)? else {
            return Ok(SlotValues::default());
        };
        let clsid = optional(
            fx.get_value::<String, _>(slot.clsid_value()),
            "read a class ID",
        )?;
        let modes = optional(
            fx.get_value::<Vec<String>, _>(slot.modes_value()),
            "read the modes",
        )?;
        Ok(SlotValues {
            clsid: clsid.filter(|text| !text.trim().is_empty()),
            modes,
        })
    }

    fn write_slot(&mut self, id: &str, slot: Slot, values: &SlotValues) -> Result<(), SystemError> {
        // Administrators may set values here but not create keys (the old scripts found out), so
        // the key is opened for exactly that right.
        let fx = self
            .root
            .open_subkey_with_flags(self.fx_path(id), KEY_SET_VALUE | KEY_QUERY_VALUE)
            .map_err(|e| error("open FxProperties to write", &e))?;
        let set_modes = |fx: &RegKey| match &values.modes {
            Some(modes) => fx
                .set_value(slot.modes_value(), modes)
                .map_err(|e| error("write the modes", &e)),
            None => delete_value(fx, slot.modes_value()),
        };
        let set_clsid = |fx: &RegKey| match &values.clsid {
            Some(clsid) => fx
                .set_value(slot.clsid_value(), clsid)
                .map_err(|e| error("write the class ID", &e)),
            None => delete_value(fx, slot.clsid_value()),
        };
        // The class ID is the switch: written last when something goes in, first when it goes out.
        if values.clsid.is_some() {
            set_modes(&fx)?;
            set_clsid(&fx)
        } else {
            set_clsid(&fx)?;
            set_modes(&fx)
        }
    }

    fn enhancements_off(&self, id: &str) -> Result<bool, SystemError> {
        let Some(fx) = self.open_fx(id)? else {
            return Ok(false);
        };
        let value = optional(
            fx.get_value::<u32, _>(ENHANCEMENTS_OFF_VALUE),
            "read the switch",
        )?;
        Ok(value.is_some_and(|v| v != 0))
    }

    fn com_class(&self) -> Result<ClassState, SystemError> {
        let Some(class) = optional(
            self.root.open_subkey_with_flags(self.com_path(), KEY_READ),
            "open the COM class",
        )?
        else {
            return Ok(ClassState::Missing);
        };
        let Some(server) = optional(
            class.open_subkey_with_flags("InprocServer32", KEY_READ),
            "open InprocServer32",
        )?
        else {
            return Ok(ClassState::Wrong);
        };
        let path = optional(server.get_value::<String, _>(""), "read the DLL path")?;
        let model = optional(
            server.get_value::<String, _>("ThreadingModel"),
            "read the threading model",
        )?;
        let wanted = self.layout.installed_dll();
        let right_path = path.is_some_and(|p| same_path(&p, &wanted));
        let right_model = model.is_some_and(|m| m.eq_ignore_ascii_case("Both"));
        Ok(if right_path && right_model {
            ClassState::Ok
        } else {
            ClassState::Wrong
        })
    }

    fn write_com_class(&mut self) -> Result<(), SystemError> {
        let (class, _) = self
            .root
            .create_subkey(self.com_path())
            .map_err(|e| error("create the COM class", &e))?;
        class
            .set_value("", &APO_NAME)
            .map_err(|e| error("write the COM class name", &e))?;
        let (server, _) = class
            .create_subkey("InprocServer32")
            .map_err(|e| error("create InprocServer32", &e))?;
        let dll = self.layout.installed_dll().to_string_lossy().into_owned();
        server
            .set_value("", &dll)
            .map_err(|e| error("write the DLL path", &e))?;
        server
            .set_value("ThreadingModel", &"Both")
            .map_err(|e| error("write the threading model", &e))
    }

    fn apo_class(&self) -> Result<ClassState, SystemError> {
        let Some(key) = optional(
            self.root.open_subkey_with_flags(self.apo_path(), KEY_READ),
            "open the APO description",
        )?
        else {
            return Ok(ClassState::Missing);
        };
        for (name, wanted) in apo_values() {
            let ok = match wanted {
                Wanted::Text(text) => {
                    optional(key.get_value::<String, _>(name), "read an APO value")?
                        .is_some_and(|v| v.eq_ignore_ascii_case(text))
                }
                Wanted::Number(number) => {
                    optional(key.get_value::<u32, _>(name), "read an APO value")? == Some(number)
                }
            };
            if !ok {
                return Ok(ClassState::Wrong);
            }
        }
        Ok(ClassState::Ok)
    }

    fn write_apo_class(&mut self) -> Result<(), SystemError> {
        let (key, _) = self
            .root
            .create_subkey(self.apo_path())
            .map_err(|e| error("create the APO description", &e))?;
        for (name, wanted) in apo_values() {
            match wanted {
                Wanted::Text(text) => key.set_value(name, &text),
                Wanted::Number(number) => key.set_value(name, &number),
            }
            .map_err(|e| error("write an APO value", &e))?;
        }
        Ok(())
    }

    fn dll(&self) -> Result<DllState, SystemError> {
        let installed = self.layout.installed_dll();
        let source = self.layout.source_dll();
        let Some(installed_bytes) = optional(fs::read(&installed), "read the installed DLL")?
        else {
            return Ok(DllState::Missing);
        };
        // Without a source copy there is nothing to compare with and nothing to restore from.
        let Some(source_bytes) = optional(fs::read(&source), "read the source copy of the DLL")?
        else {
            return Ok(DllState::Ok);
        };
        Ok(if installed_bytes == source_bytes {
            DllState::Ok
        } else {
            DllState::Different
        })
    }

    fn restore_dll(&mut self) -> Result<(), SystemError> {
        let source = self.layout.source_dll();
        let installed = self.layout.installed_dll();
        if !source.exists() {
            return Err(SystemError(format!(
                "no source copy of the DLL at {}",
                source.display()
            )));
        }
        if let Some(dir) = installed.parent() {
            fs::create_dir_all(dir).map_err(|e| error("create the install folder", &e))?;
        }
        fs::copy(&source, &installed)
            .map(|_| ())
            .map_err(|e| error("copy the DLL (is it loaded by the audio engine?)", &e))
    }

    fn restart_audio(&mut self) -> Result<(), SystemError> {
        crate::audio::restart_quietly().map_err(|e| SystemError(format!("{e:#}")))
    }
}

fn same_path(text: &str, path: &Path) -> bool {
    text.eq_ignore_ascii_case(&path.to_string_lossy())
}

enum Wanted {
    Text(&'static str),
    Number(u32),
}

/// What the old registration script wrote under `AudioProcessingObjects\{clsid}`.
fn apo_values() -> [(&'static str, Wanted); 12] {
    [
        ("FriendlyName", Wanted::Text(APO_NAME)),
        ("Copyright", Wanted::Text(APO_COPYRIGHT)),
        ("MajorVersion", Wanted::Number(1)),
        ("MinorVersion", Wanted::Number(0)),
        ("Flags", Wanted::Number(APO_FLAGS)),
        ("MinInputConnections", Wanted::Number(1)),
        ("MaxInputConnections", Wanted::Number(1)),
        ("MinOutputConnections", Wanted::Number(1)),
        ("MaxOutputConnections", Wanted::Number(1)),
        ("MaxInstances", Wanted::Number(u32::MAX)),
        ("NumAPOInterfaces", Wanted::Number(1)),
        ("APOInterface0", Wanted::Text(IID_APO)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slot::DEFAULT_MODE;
    use winreg::enums::HKEY_CURRENT_USER;

    const ID: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const FOREIGN: &str = "{11111111-2222-3333-4444-555555555555}";

    /// A scratch copy of the places we touch, under HKCU, and a scratch folder for the DLL;
    /// both are removed at the end.
    struct Scratch {
        system: WindowsSystem,
        prefix: String,
        dir: std::path::PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let tag = format!("{}-{name}", std::process::id());
            let prefix = format!(r"Software\sfx-install-tests\{tag}\");
            let dir = std::env::temp_dir().join(format!("sfx-install-winsys-{tag}"));
            let _ = fs::remove_dir_all(&dir);
            let root = RegKey::predef(HKEY_CURRENT_USER);
            let system = WindowsSystem::under(root, &prefix, Layout::under(&dir));
            Self {
                system,
                prefix,
                dir,
            }
        }

        fn root(&self) -> RegKey {
            RegKey::predef(HKEY_CURRENT_USER)
        }

        /// An endpoint with an `FxProperties` key, the way Windows has it.
        fn add_endpoint(&self, id: &str, name: &str, state: u32) -> RegKey {
            let key_path = self.system.endpoint_path(id);
            let (endpoint, _) = self.root().create_subkey(&key_path).unwrap();
            endpoint.set_value("DeviceState", &state).unwrap();
            let (properties, _) = endpoint.create_subkey("Properties").unwrap();
            properties.set_value(NAME_VALUE, &name).unwrap();
            endpoint.create_subkey("FxProperties").unwrap().0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let top = self.prefix.trim_end_matches('\\');
            let _ = self.root().delete_subkey_all(top);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_slot_round_trips_and_a_none_removes_the_value() {
        let mut scratch = Scratch::new("slot");
        scratch.add_endpoint(ID, "Test", 1);
        assert!(scratch.system.read_slot(ID, Slot::Efx).unwrap().is_free());

        scratch
            .system
            .write_slot(ID, Slot::Efx, &SlotValues::ours())
            .unwrap();
        let read = scratch.system.read_slot(ID, Slot::Efx).unwrap();
        assert_eq!(read, SlotValues::ours());
        assert!(read.is_registered());
        assert!(scratch.system.read_slot(ID, Slot::Mfx).unwrap().is_free());

        scratch
            .system
            .write_slot(ID, Slot::Efx, &SlotValues::default())
            .unwrap();
        assert!(scratch.system.read_slot(ID, Slot::Efx).unwrap().is_free());
        // Removing what is not there is not an error.
        scratch
            .system
            .write_slot(ID, Slot::Efx, &SlotValues::default())
            .unwrap();
    }

    #[test]
    fn a_foreign_apo_and_its_modes_are_read_as_they_are() {
        let mut scratch = Scratch::new("foreign");
        scratch.add_endpoint(ID, "Test", 1);
        let foreign = SlotValues {
            clsid: Some(FOREIGN.to_string()),
            modes: Some(vec![DEFAULT_MODE.to_string(), "{aa}".to_string()]),
        };
        scratch.system.write_slot(ID, Slot::Sfx, &foreign).unwrap();
        assert_eq!(scratch.system.read_slot(ID, Slot::Sfx).unwrap(), foreign);
    }

    #[test]
    fn endpoints_are_found_with_their_names_and_states() {
        let scratch = Scratch::new("list");
        scratch.add_endpoint(ID, "HyperX", 1);
        scratch.add_endpoint("35393ece-fd95-4e26-a094-a91b634e9e10", "Monitor", 4);
        let mut list = scratch.system.endpoints().unwrap();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].name, "HyperX");
        assert!(list[0].active);
        assert_eq!(list[0].id, ID);
        assert!(!list[1].active);

        assert!(scratch.system.endpoint_exists(ID).unwrap());
        assert!(
            !scratch
                .system
                .endpoint_exists("00000000-0000-0000-0000-000000000000")
                .unwrap()
        );
    }

    #[test]
    fn the_identity_is_the_adapter_and_the_name_and_the_endpoints_are_listed() {
        const OTHER: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
        let scratch = Scratch::new("identity");
        scratch.add_endpoint(ID, "HyperX Cloud 2", 1);
        scratch.add_endpoint(OTHER, "Speakers", 1);
        let adapter = r"{1}.USB\VID_0951&PID_16A4&MI_00\7&3321D09B&0&0000";
        let key = scratch
            .root()
            .open_subkey_with_flags(
                format!("{}\\Properties", scratch.system.endpoint_path(ID)),
                KEY_SET_VALUE,
            )
            .unwrap();
        key.set_value(ADAPTER_VALUE, &adapter).unwrap();

        assert_eq!(
            scratch.system.identity(ID).unwrap(),
            Some(Identity {
                adapter: adapter.to_string(),
                name: "HyperX Cloud 2".to_string()
            })
        );
        assert_eq!(
            scratch.system.identity(OTHER).unwrap(),
            None,
            "no adapter recorded"
        );
        assert_eq!(
            scratch
                .system
                .identity("00000000-0000-0000-0000-000000000000")
                .unwrap(),
            None
        );
        let mut listed = scratch.system.render_endpoints().unwrap();
        listed.sort();
        assert_eq!(listed, [OTHER.to_string(), ID.to_string()]);
    }

    #[test]
    fn enhancements_off_is_a_dword_that_exists_only_while_off() {
        let scratch = Scratch::new("enh");
        let fx = scratch.add_endpoint(ID, "Test", 1);
        assert!(!scratch.system.enhancements_off(ID).unwrap());
        fx.set_value(ENHANCEMENTS_OFF_VALUE, &1u32).unwrap();
        assert!(scratch.system.enhancements_off(ID).unwrap());
        fx.set_value(ENHANCEMENTS_OFF_VALUE, &0u32).unwrap();
        assert!(!scratch.system.enhancements_off(ID).unwrap());
    }

    #[test]
    fn the_classes_are_missing_then_written_then_wrong_when_changed() {
        let mut scratch = Scratch::new("classes");
        assert_eq!(scratch.system.com_class().unwrap(), ClassState::Missing);
        assert_eq!(scratch.system.apo_class().unwrap(), ClassState::Missing);

        scratch.system.write_com_class().unwrap();
        scratch.system.write_apo_class().unwrap();
        assert_eq!(scratch.system.com_class().unwrap(), ClassState::Ok);
        assert_eq!(scratch.system.apo_class().unwrap(), ClassState::Ok);

        let server = scratch
            .root()
            .open_subkey_with_flags(
                format!(r"{}\InprocServer32", scratch.system.com_path()),
                KEY_SET_VALUE,
            )
            .unwrap();
        server.set_value("", &r"C:\somewhere\else.dll").unwrap();
        assert_eq!(scratch.system.com_class().unwrap(), ClassState::Wrong);
        scratch.system.write_com_class().unwrap();
        assert_eq!(scratch.system.com_class().unwrap(), ClassState::Ok);

        let apo = scratch
            .root()
            .open_subkey_with_flags(scratch.system.apo_path(), KEY_SET_VALUE)
            .unwrap();
        apo.set_value("Flags", &1u32).unwrap();
        assert_eq!(scratch.system.apo_class().unwrap(), ClassState::Wrong);
        scratch.system.write_apo_class().unwrap();
        assert_eq!(scratch.system.apo_class().unwrap(), ClassState::Ok);
    }

    #[test]
    fn the_classes_can_be_removed_and_the_apo_has_a_name() {
        let mut scratch = Scratch::new("remove");
        scratch.system.remove_classes().unwrap();
        scratch.system.write_com_class().unwrap();
        scratch.system.write_apo_class().unwrap();
        assert_eq!(
            scratch.system.apo_name(APO_CLSID).as_deref(),
            Some("System Audio FX")
        );
        assert_eq!(scratch.system.apo_name(FOREIGN), None);
        scratch.system.remove_classes().unwrap();
        assert_eq!(scratch.system.com_class().unwrap(), ClassState::Missing);
        assert_eq!(scratch.system.apo_class().unwrap(), ClassState::Missing);
    }

    #[test]
    fn the_dll_is_missing_different_or_ok_and_restore_copies_the_source() {
        let mut scratch = Scratch::new("dll");
        let layout = scratch.system.layout().clone();
        assert_eq!(scratch.system.dll().unwrap(), DllState::Missing);
        assert!(scratch.system.restore_dll().is_err());

        fs::create_dir_all(layout.bin_dir()).unwrap();
        fs::write(layout.source_dll(), b"version 1").unwrap();
        assert_eq!(scratch.system.dll().unwrap(), DllState::Missing);
        scratch.system.restore_dll().unwrap();
        assert_eq!(scratch.system.dll().unwrap(), DllState::Ok);

        fs::write(layout.installed_dll(), b"version 0").unwrap();
        assert_eq!(scratch.system.dll().unwrap(), DllState::Different);
        scratch.system.restore_dll().unwrap();
        assert_eq!(fs::read(layout.installed_dll()).unwrap(), b"version 1");
        assert_eq!(scratch.system.dll().unwrap(), DllState::Ok);

        // No source copy: nothing to compare with, so it is taken as fine.
        fs::remove_file(layout.source_dll()).unwrap();
        assert_eq!(scratch.system.dll().unwrap(), DllState::Ok);
    }

    #[test]
    fn a_driver_update_is_repaired_through_the_real_registry_code() {
        use crate::config::InstallConfig;
        use crate::device::{AddOptions, add_device};
        use crate::plan::{Registration, apply, plan};
        use crate::system::observe;

        let mut scratch = Scratch::new("repair");
        let fx = scratch.add_endpoint(ID, "Test", 1);
        let layout = scratch.system.layout().clone();
        fs::create_dir_all(layout.bin_dir()).unwrap();
        fs::write(layout.source_dll(), b"dll").unwrap();
        scratch.system.restore_dll().unwrap();
        scratch.system.write_com_class().unwrap();
        scratch.system.write_apo_class().unwrap();

        let mut config = InstallConfig::default();
        let slot = add_device(&mut config, &mut scratch.system, ID, AddOptions::default()).unwrap();
        assert_eq!(slot, Slot::Efx);
        let clean = plan(&config, &observe(&scratch.system, &config).unwrap());
        assert!(clean.actions.is_empty());

        // What a driver update does: our values go, the DLL and the classes stay.
        fx.delete_value(Slot::Efx.clsid_value()).unwrap();
        fx.delete_value(Slot::Efx.modes_value()).unwrap();
        let broken = plan(&config, &observe(&scratch.system, &config).unwrap());
        assert_eq!(broken.devices[0].registration, Registration::NeedsRepair);

        let outcomes = apply(&broken, &mut scratch.system);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        let again = plan(&config, &observe(&scratch.system, &config).unwrap());
        assert!(again.actions.is_empty());
    }
}
