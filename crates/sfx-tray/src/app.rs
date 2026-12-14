//! What the tray does when the owner uses its menu: the part that can be tested without a
//! window (D-59). `gui` is the thin layer that shows the icon and calls this.

use std::path::PathBuf;

use serde_json::Value;
use sfx_ipc::protocol::{PresetParams, PresetsResult, Request, method};

use crate::autostart::Autostart;
use crate::menu::{Action, MenuModel};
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

    /// What the menu should show now.
    pub fn model(&self) -> MenuModel {
        let presets = self
            .call(method::PRESETS, Value::Null)
            .ok()
            .and_then(|result| serde_json::from_value::<PresetsResult>(result).ok())
            .unwrap_or(PresetsResult {
                presets: Vec::new(),
            });
        MenuModel::new(&presets, self.autostart.is_enabled())
    }

    /// Does what a click on a menu item means. The error is a line for the log.
    pub fn perform(&self, action: &Action) -> Result<Outcome, String> {
        match action {
            Action::ApplyPreset(name) => {
                let params = serde_json::to_value(PresetParams { name: name.clone() })
                    .map_err(|e| e.to_string())?;
                self.call(method::PRESET_APPLY, params)?;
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
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let response = self.service.handle(&Request {
            id: 0,
            method: method.into(),
            params,
        });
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
    use crate::service::{Locations, Service};
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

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
        let names: Vec<_> = model.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Loud"]);
        assert!(!model.autostart);
    }

    #[test]
    fn applying_a_preset_writes_it_and_the_model_marks_it() {
        let fixture = Fixture::new("apply");
        fixture.preset("Loud", LOUD);
        let outcome = fixture
            .app
            .perform(&Action::ApplyPreset("Loud".into()))
            .unwrap();
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(fs::read_to_string(&fixture.locations.config).unwrap(), LOUD);
        assert!(fixture.app.model().presets[0].current);
    }

    #[test]
    fn applying_a_preset_that_is_gone_says_why_and_changes_nothing() {
        let fixture = Fixture::new("apply-gone");
        let error = fixture
            .app
            .perform(&Action::ApplyPreset("Gone".into()))
            .unwrap_err();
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
