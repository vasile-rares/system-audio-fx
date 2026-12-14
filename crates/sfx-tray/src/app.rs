//! What the tray does when the owner uses its menu: the part that can be tested without a
//! window (D-59). `gui` is the thin layer that shows the icon and calls this.

use std::path::PathBuf;

use serde_json::Value;
use sfx_ipc::protocol::{DevicesResult, PresetParams, PresetsResult, Request, method};

use crate::autostart::Autostart;
use crate::menu::{Action, DeviceMenu, MenuModel};
use crate::service::{Locations, Service};

/// What the caller must still do after an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Exit,
    /// Show this folder in Explorer.
    Open(PathBuf),
}

#[derive(Debug)]
pub struct App {
    service: Service,
    locations: Locations,
    autostart: Autostart,
    /// The program Windows starts at sign-in when autostart is on.
    exe: PathBuf,
}

impl App {
    pub fn new(service: Service, locations: Locations, autostart: Autostart, exe: PathBuf) -> Self {
        Self {
            service,
            locations,
            autostart,
            exe,
        }
    }

    /// What the menu should show now: a flat list of presets with at most one managed endpoint,
    /// a submenu per endpoint with more (D-60).
    pub fn model(&self) -> MenuModel {
        let autostart = self.autostart.is_enabled();
        let devices = self
            .call(None, method::DEVICES, Value::Null)
            .ok()
            .and_then(|result| serde_json::from_value::<DevicesResult>(result).ok())
            .map(|result| result.devices)
            .unwrap_or_default();
        if devices.len() < 2 {
            return MenuModel::flat(&self.presets_of(None), autostart);
        }
        let menus = devices
            .iter()
            .map(|device| {
                DeviceMenu::new(
                    &device.id,
                    &device.name,
                    device.is_default,
                    &self.presets_of(Some(&device.id)),
                )
            })
            .collect();
        MenuModel::per_device(menus, autostart)
    }

    /// The presets as one endpoint sees them (none for an endpoint that cannot be reached).
    fn presets_of(&self, endpoint: Option<&str>) -> PresetsResult {
        self.call(endpoint, method::PRESETS, Value::Null)
            .ok()
            .and_then(|result| serde_json::from_value::<PresetsResult>(result).ok())
            .unwrap_or(PresetsResult {
                presets: Vec::new(),
            })
    }

    /// Does what a click on a menu item means. The error is a line for the log.
    pub fn perform(&self, action: &Action) -> Result<Outcome, String> {
        match action {
            Action::ApplyPreset { device, name } => {
                let params = serde_json::to_value(PresetParams { name: name.clone() })
                    .map_err(|e| e.to_string())?;
                self.call(device.as_deref(), method::PRESET_APPLY, params)?;
                Ok(Outcome::Done)
            }
            Action::OpenPresetsFolder => {
                std::fs::create_dir_all(&self.locations.presets_dir)
                    .map_err(|e| format!("cannot make the presets folder: {e}"))?;
                Ok(Outcome::Open(self.locations.presets_dir.clone()))
            }
            Action::ToggleAutostart => {
                let result = if self.autostart.is_enabled() {
                    self.autostart.disable()
                } else {
                    self.autostart.enable(&self.exe)
                };
                result
                    .map(|()| Outcome::Done)
                    .map_err(|e| format!("cannot change the autostart setting: {e}"))
            }
            Action::Exit => Ok(Outcome::Exit),
        }
    }

    /// The same commands the pipe answers, called in this process.
    fn call(&self, endpoint: Option<&str>, method: &str, params: Value) -> Result<Value, String> {
        let response = self
            .service
            .handle(&Request::new(0, method, params).for_endpoint(endpoint));
        if response.ok {
            Ok(response.result.unwrap_or(Value::Null))
        } else {
            let error = response.error;
            Err(error.map_or_else(
                || "the command failed".to_string(),
                |e| format!("{}: {}", e.code, e.message),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autostart::Autostart;
    use crate::menu::Presets;
    use crate::service::{Locations, Service};
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    fn apply(device: Option<&str>, name: &str) -> Action {
        Action::ApplyPreset {
            device: device.map(str::to_string),
            name: name.into(),
        }
    }

    const CONFIG: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -3 } ] }"#;
    const LOUD: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": 6 } ] }"#;

    struct Fixture {
        dir: PathBuf,
        key: String,
        locations: Locations,
        app: App,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-tray-app-tests")
                .join(format!("{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let locations = Locations::under(&dir);
            fs::create_dir_all(locations.config.parent().unwrap()).unwrap();
            fs::write(&locations.config, CONFIG).unwrap();
            let service = Service::new(locations.clone()).with_probe(Duration::from_millis(5));
            let key = format!(
                r"Software\system-audio-fx-tests\app-{}-{name}",
                std::process::id()
            );
            let app = App::new(
                service,
                locations.clone(),
                Autostart::at(&key, "system-audio-fx"),
                PathBuf::from(r"C:\x\sfx-tray.exe"),
            );
            Self {
                dir,
                key,
                locations,
                app,
            }
        }

        fn preset(&self, name: &str, text: &str) {
            fs::create_dir_all(&self.locations.presets_dir).unwrap();
            fs::write(
                self.locations.presets_dir.join(format!("{name}.json")),
                text,
            )
            .unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
            crate::autostart::delete_key_for_tests(&self.key);
        }
    }

    #[test]
    fn the_model_lists_the_good_presets_and_the_autostart_state() {
        let fixture = Fixture::new("model");
        fixture.preset("Loud", LOUD);
        fixture.preset("Broken", "{ nope");
        let model = fixture.app.model();
        let Presets::Flat(items) = &model.presets else {
            panic!("with no managed endpoint the menu is flat");
        };
        let names: Vec<_> = items.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Loud"]);
        assert!(!model.autostart);
    }

    #[test]
    fn applying_a_preset_writes_it_and_the_model_marks_it() {
        let fixture = Fixture::new("apply");
        fixture.preset("Loud", LOUD);
        let outcome = fixture.app.perform(&apply(None, "Loud")).unwrap();
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(fs::read_to_string(&fixture.locations.config).unwrap(), LOUD);
        let Presets::Flat(items) = fixture.app.model().presets else {
            panic!("expected a flat menu");
        };
        assert!(items[0].current);
    }

    #[test]
    fn with_two_managed_endpoints_the_menu_has_a_submenu_each_and_a_click_changes_only_its_own() {
        use crate::devices::{Device, FixedDevices};
        use std::sync::Arc;

        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
        let mut fixture = Fixture::new("two");
        fixture.preset("Loud", LOUD);
        fixture.app = App::new(
            Service::new(fixture.locations.clone())
                .with_probe(Duration::from_millis(5))
                .with_devices(Arc::new(FixedDevices {
                    devices: vec![
                        Device {
                            id: HYPERX.into(),
                            name: "HyperX Cloud 2".into(),
                        },
                        Device {
                            id: MONITOR.into(),
                            name: "VG248".into(),
                        },
                    ],
                    default: Some(MONITOR.into()),
                })),
            fixture.locations.clone(),
            Autostart::at(&fixture.key, "system-audio-fx"),
            PathBuf::from(r"C:\x\sfx-tray.exe"),
        );

        let Presets::PerDevice(devices) = fixture.app.model().presets else {
            panic!("two managed endpoints give a submenu each");
        };
        let labels: Vec<_> = devices.iter().map(|d| d.label()).collect();
        assert_eq!(labels, ["HyperX Cloud 2", "VG248 (default)"]);

        fixture.app.perform(&apply(Some(HYPERX), "Loud")).unwrap();
        assert_eq!(
            fs::read_to_string(fixture.locations.config_of(HYPERX)).unwrap(),
            LOUD
        );
        assert!(!fixture.locations.config_of(MONITOR).exists());
        let Presets::PerDevice(devices) = fixture.app.model().presets else {
            panic!("still a submenu each");
        };
        assert!(devices[0].presets[0].current, "HyperX has Loud");
        assert!(!devices[1].presets[0].current, "VG248 does not");
    }

    #[test]
    fn applying_a_preset_that_is_gone_says_why_and_changes_nothing() {
        let fixture = Fixture::new("apply-gone");
        let error = fixture.app.perform(&apply(None, "Gone")).unwrap_err();
        assert!(error.contains("preset_not_found"), "{error}");
        assert_eq!(
            fs::read_to_string(&fixture.locations.config).unwrap(),
            CONFIG
        );
    }

    #[test]
    fn open_folder_makes_the_folder_and_names_it() {
        let fixture = Fixture::new("open");
        assert!(!fixture.locations.presets_dir.exists());
        let outcome = fixture.app.perform(&Action::OpenPresetsFolder).unwrap();
        assert_eq!(
            outcome,
            Outcome::Open(fixture.locations.presets_dir.clone())
        );
        assert!(fixture.locations.presets_dir.is_dir());
    }

    #[test]
    fn the_autostart_item_flips_the_registry_value() {
        let fixture = Fixture::new("autostart");
        assert_eq!(
            fixture.app.perform(&Action::ToggleAutostart).unwrap(),
            Outcome::Done
        );
        assert!(fixture.app.model().autostart);
        fixture.app.perform(&Action::ToggleAutostart).unwrap();
        assert!(!fixture.app.model().autostart);
    }

    #[test]
    fn exit_is_exit() {
        let fixture = Fixture::new("exit");
        assert_eq!(fixture.app.perform(&Action::Exit).unwrap(), Outcome::Exit);
    }
}
