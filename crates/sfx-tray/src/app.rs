//! What the tray does when the owner uses its menu: the part that can be tested without a
//! window (D-59). `gui` is the thin layer that shows the icon and calls this.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::Value;
use sfx_ipc::install_status::{Moved, StatusFile};
use sfx_ipc::paths::normalize_endpoint_id;
use sfx_ipc::protocol::{DevicesResult, PresetParams, PresetsResult, Request, method};

use crate::apprules::{Machine, Step, may_apply, wanted};
use crate::autostart::Autostart;
use crate::hotkeys::{self, Command};
use crate::installwatch::InstallWatch;
use crate::menu::{Action, DeviceMenu, MenuModel};
use crate::service::{Locations, Service};
use crate::sessions::{NoSessions, SessionSource};

/// What the caller must still do after an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Exit,
    /// Show this folder in Explorer.
    Open(PathBuf),
    /// Open this address (a `ms-settings:` page) the way the Start menu would.
    OpenUri(String),
    /// Start this program (the interface); the tray keeps it to one window.
    Launch(PathBuf),
}

/// The interface, installed next to the tray.
const INTERFACE_EXE: &str = "sfx-ui.exe";

/// The Settings page with the "Audio enhancements" switch of every device.
const SOUND_SETTINGS: &str = "ms-settings:sound";

#[derive(Debug)]
pub struct App {
    service: Service,
    locations: Locations,
    autostart: Autostart,
    /// The program Windows starts at sign-in when autostart is on.
    exe: PathBuf,
    sessions: Arc<dyn SessionSource>,
    /// Which endpoints are under an application rule; made at the first `tick`, when the clock
    /// is known and `tray.json` can say what a previous run left behind.
    rules: Mutex<Option<Machine>>,
    /// What the install service's status file said last (D-70).
    install: Mutex<InstallWatch>,
    /// The re-adoptions already applied to `tray.json` (D-71).
    moves_applied: Mutex<Vec<Moved>>,
}

impl App {
    /// An app that sees no sessions: application rules never apply. The real tray adds
    /// `SystemSessions` with `with_sessions`.
    pub fn new(service: Service, locations: Locations, autostart: Autostart, exe: PathBuf) -> Self {
        Self {
            service,
            locations,
            autostart,
            exe,
            sessions: Arc::new(NoSessions),
            rules: Mutex::new(None),
            install: Mutex::new(InstallWatch::default()),
            moves_applied: Mutex::new(Vec::new()),
        }
    }

    pub fn with_sessions(mut self, sessions: Arc<dyn SessionSource>) -> Self {
        self.sessions = sessions;
        self
    }

    /// The shortcuts of `tray.json`.
    pub fn hotkeys(&self) -> Vec<crate::state::Hotkey> {
        self.service.hotkeys()
    }

    /// A shortcut was pressed (D-62): applies the preset it means to the device it names, or to
    /// the Windows default one. The line says what happened, for a balloon and the log.
    pub fn press(&self, command: &Command, device: Option<&str>) -> Result<String, String> {
        let name = match command {
            Command::Preset(name) => name.clone(),
            Command::Next | Command::Previous => {
                let presets = self.presets_of(device).presets;
                let good: Vec<String> = presets
                    .iter()
                    .filter(|preset| preset.ok)
                    .map(|preset| preset.name.clone())
                    .collect();
                let current = presets
                    .iter()
                    .find(|preset| preset.current)
                    .map(|preset| preset.name.as_str());
                hotkeys::cycle(&good, current, *command == Command::Next)
                    .cloned()
                    .ok_or("there is no preset to choose")?
            }
        };
        self.perform(&Action::ApplyPreset {
            device: device.map(str::to_string),
            name: name.clone(),
        })?;
        Ok(match self.device_label(device) {
            Some(label) => format!("{name} on {label}"),
            None => name,
        })
    }

    /// The name of the device a command with this `device` works on, when it is a known one.
    fn device_label(&self, device: Option<&str>) -> Option<String> {
        let listed = self
            .call(None, method::DEVICES, Value::Null)
            .ok()
            .and_then(|result| serde_json::from_value::<DevicesResult>(result).ok())?
            .devices;
        let wanted = device.and_then(normalize_endpoint_id);
        let found = match (&wanted, listed.as_slice()) {
            (Some(id), _) => listed.iter().find(|d| &d.id == id),
            (None, [only]) => Some(only),
            (None, _) => listed.iter().find(|d| d.is_default),
        };
        found.map(|d| d.name.clone())
    }

    /// One look at the audio sessions (D-51, D-61): begins, switches and ends application rules.
    /// Returns the lines for the log; empty when nothing happened. Cheap when no rule names an
    /// application and none is in force.
    pub fn tick(&self, now: Instant) -> Vec<String> {
        let Ok(mut guard) = self.rules.lock() else {
            return Vec::new();
        };
        let machine = guard.get_or_insert_with(|| Machine::resume(self.service.resumable(), now));
        let rules = self.service.app_rules();
        if rules.is_empty() && machine.is_idle() {
            return Vec::new();
        }
        let managed = self.service.managed_ids();
        let wanted_presets: BTreeMap<String, Option<String>> = managed
            .into_iter()
            .map(|endpoint| {
                let preset = may_apply(&rules, &endpoint)
                    .then(|| {
                        let apps = self.sessions.apps_on(&endpoint);
                        wanted(&rules, &endpoint, &apps).map(|rule| rule.preset.clone())
                    })
                    .flatten();
                (endpoint, preset)
            })
            .collect();
        machine
            .tick(now, &wanted_presets)
            .into_iter()
            .map(|step| match step {
                Step::Begin { endpoint, preset } | Step::Switch { endpoint, preset } => {
                    self.service.begin_rule(&endpoint, &preset)
                }
                Step::End { endpoint } => self.service.end_rule(&endpoint),
            })
            .collect()
    }

    /// One look at the install service's status file (D-64, D-70): the lines for a balloon and
    /// the log, empty when nothing changed. `now` is unix seconds. A missing or unreadable file
    /// is silence: the service may not be installed.
    pub fn install_notices(&self, now: u64) -> Vec<String> {
        let status = std::fs::read_to_string(&self.locations.install_status)
            .ok()
            .and_then(|text| StatusFile::parse(&text));
        if let Some(status) = &status {
            self.apply_moves(&status.moved);
        }
        let Ok(mut watch) = self.install.lock() else {
            return Vec::new();
        };
        let notices = watch.look(status, now);
        if notices.is_empty() {
            return Vec::new();
        }
        let names = self.device_names();
        let name = |id: &str| {
            names
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.chars().take(8).collect())
        };
        notices.iter().map(|notice| notice.text(&name)).collect()
    }

    /// Moves what `tray.json` holds for a device that the install service followed to a new
    /// endpoint (D-71). Each entry is applied once per run; applying it again would change nothing.
    fn apply_moves(&self, moved: &[Moved]) {
        let Ok(mut applied) = self.moves_applied.lock() else {
            return;
        };
        for entry in moved {
            if !applied.contains(entry) {
                self.service.endpoint_moved(&entry.from, &entry.to);
                applied.push(entry.clone());
            }
        }
    }

    /// The managed endpoints by GUID, with the names the menu uses.
    fn device_names(&self) -> BTreeMap<String, String> {
        self.call(None, method::DEVICES, Value::Null)
            .ok()
            .and_then(|result| serde_json::from_value::<DevicesResult>(result).ok())
            .map(|result| result.devices.into_iter().map(|d| (d.id, d.name)).collect())
            .unwrap_or_default()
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
            Action::OpenInterface => Ok(Outcome::Launch(self.exe.with_file_name(INTERFACE_EXE))),
            Action::OpenPresetsFolder => {
                std::fs::create_dir_all(&self.locations.presets_dir)
                    .map_err(|e| format!("cannot make the presets folder: {e}"))?;
                Ok(Outcome::Open(self.locations.presets_dir.clone()))
            }
            Action::OpenSoundSettings => Ok(Outcome::OpenUri(SOUND_SETTINGS.to_string())),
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
    use crate::hotkeys::Command;
    use crate::menu::Presets;
    use crate::service::{Locations, Service};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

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
    fn an_application_rule_applies_while_the_program_plays_and_is_taken_back_after_the_delay() {
        use crate::apprules::RETURN_DELAY;
        use crate::devices::{Device, FixedDevices};
        use crate::sessions::FixedSessions;
        use crate::state::{Rule, TrayState};

        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
        let mut fixture = Fixture::new("rules");
        fixture.preset("Loud", LOUD);
        let sessions = Arc::new(FixedSessions::default());
        let device = |id: &str, name: &str| Device {
            id: id.into(),
            name: name.into(),
        };
        fixture.app = App::new(
            Service::new(fixture.locations.clone())
                .with_probe(Duration::from_millis(5))
                .with_devices(Arc::new(FixedDevices {
                    devices: vec![device(HYPERX, "HyperX"), device(MONITOR, "VG248")],
                    default: None,
                })),
            fixture.locations.clone(),
            Autostart::at(&fixture.key, "system-audio-fx"),
            PathBuf::from(r"C:\x\sfx-tray.exe"),
        )
        .with_sessions(sessions.clone());
        TrayState {
            rules: vec![Rule {
                device: None,
                app: Some("Game.exe".into()),
                preset: "Loud".into(),
                name: None,
            }],
            ..TrayState::default()
        }
        .save(&fixture.locations.tray)
        .unwrap();
        let t0 = Instant::now();

        assert!(fixture.app.tick(t0).is_empty(), "nothing plays");
        sessions.set(MONITOR, &["game.exe"]);
        let lines = fixture.app.tick(t0);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("VG248"), "{lines:?}");
        assert_eq!(
            fs::read_to_string(fixture.locations.config_of(MONITOR)).unwrap(),
            LOUD
        );
        assert!(!fixture.locations.config_of(HYPERX).exists());
        assert!(fixture.app.tick(t0).is_empty(), "no second begin");

        sessions.set(MONITOR, &[]);
        assert!(fixture.app.tick(t0).is_empty());
        assert!(fixture.app.tick(t0 + RETURN_DELAY / 2).is_empty());
        let lines = fixture.app.tick(t0 + RETURN_DELAY);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(!fixture.locations.config_of(MONITOR).exists());
        assert!(fixture.app.tick(t0 + RETURN_DELAY * 2).is_empty());
    }

    #[test]
    fn a_tray_restarted_in_the_middle_of_a_rule_takes_it_back_when_the_program_is_gone() {
        use crate::apprules::RETURN_DELAY;
        use crate::devices::{Device, FixedDevices};
        use crate::sessions::FixedSessions;
        use crate::state::{Rule, TrayState};

        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        let fixture = Fixture::new("restart");
        fixture.preset("Loud", LOUD);
        let sessions = Arc::new(FixedSessions::default());
        let make = || {
            App::new(
                Service::new(fixture.locations.clone())
                    .with_probe(Duration::from_millis(5))
                    .with_devices(Arc::new(FixedDevices {
                        devices: vec![Device {
                            id: HYPERX.into(),
                            name: "HyperX".into(),
                        }],
                        default: None,
                    })),
                fixture.locations.clone(),
                Autostart::at(&fixture.key, "system-audio-fx"),
                PathBuf::from(r"C:\x\sfx-tray.exe"),
            )
            .with_sessions(sessions.clone())
        };
        TrayState {
            rules: vec![Rule {
                device: None,
                app: Some("game.exe".into()),
                preset: "Loud".into(),
                name: None,
            }],
            ..TrayState::default()
        }
        .save(&fixture.locations.tray)
        .unwrap();
        let t0 = Instant::now();
        sessions.set(HYPERX, &["game.exe"]);
        assert_eq!(make().tick(t0).len(), 1);

        // The tray is gone and the game too; a new tray finds the rule in tray.json.
        sessions.set(HYPERX, &[]);
        let second = make();
        assert!(second.tick(t0).is_empty());
        assert!(fixture.locations.config_of(HYPERX).exists());
        assert_eq!(second.tick(t0 + RETURN_DELAY).len(), 1);
        assert!(!fixture.locations.config_of(HYPERX).exists());
    }

    #[test]
    fn a_shortcut_applies_its_preset_and_says_what_it_did() {
        let fixture = Fixture::new("press");
        fixture.preset("Loud", LOUD);
        let said = fixture
            .app
            .press(&Command::Preset("Loud".into()), None)
            .unwrap();
        assert_eq!(said, "Loud");
        assert_eq!(fs::read_to_string(&fixture.locations.config).unwrap(), LOUD);
        let error = fixture
            .app
            .press(&Command::Preset("Gone".into()), None)
            .unwrap_err();
        assert!(error.contains("preset_not_found"), "{error}");
    }

    #[test]
    fn next_and_previous_walk_the_good_presets_and_go_round() {
        let fixture = Fixture::new("cycle");
        fixture.preset("A-quiet", CONFIG);
        fixture.preset("B-loud", LOUD);
        fixture.preset("C-broken", "{ nope");
        let press = |command: Command| fixture.app.press(&command, None).unwrap();
        assert_eq!(press(Command::Next), "A-quiet");
        assert_eq!(press(Command::Next), "B-loud");
        assert_eq!(fs::read_to_string(&fixture.locations.config).unwrap(), LOUD);
        assert_eq!(
            press(Command::Next),
            "A-quiet",
            "round, the broken one is skipped"
        );
        assert_eq!(press(Command::Previous), "B-loud");
        assert_eq!(press(Command::Previous), "A-quiet");
    }

    #[test]
    fn next_without_any_preset_is_an_error() {
        let fixture = Fixture::new("cycle-none");
        let error = fixture.app.press(&Command::Next, None).unwrap_err();
        assert!(error.contains("no preset"), "{error}");
    }

    #[test]
    fn a_shortcut_names_its_device_or_uses_the_default_one() {
        use crate::devices::{Device, FixedDevices};

        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";
        let mut fixture = Fixture::new("press-two");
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
        let loud = Command::Preset("Loud".into());
        let braces = format!("{{{}}}", HYPERX.to_uppercase());
        assert_eq!(
            fixture.app.press(&loud, Some(&braces)).unwrap(),
            "Loud on HyperX Cloud 2"
        );
        assert!(fixture.locations.config_of(HYPERX).exists());
        assert!(!fixture.locations.config_of(MONITOR).exists());
        assert_eq!(fixture.app.press(&loud, None).unwrap(), "Loud on VG248");
        assert!(fixture.locations.config_of(MONITOR).exists());
        let error = fixture
            .app
            .press(&loud, Some("11111111-2222-3333-4444-555555555555"))
            .unwrap_err();
        assert!(error.contains("unknown_endpoint"), "{error}");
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
    fn open_interface_names_the_program_next_to_the_tray() {
        let fixture = Fixture::new("interface");
        assert_eq!(
            fixture.app.perform(&Action::OpenInterface).unwrap(),
            Outcome::Launch(PathBuf::from(r"C:\x\sfx-ui.exe"))
        );
    }

    #[test]
    fn open_sound_settings_names_the_settings_page() {
        let fixture = Fixture::new("sound");
        assert_eq!(
            fixture.app.perform(&Action::OpenSoundSettings).unwrap(),
            Outcome::OpenUri("ms-settings:sound".to_string())
        );
    }

    #[test]
    fn the_install_status_file_becomes_balloon_lines_with_device_names() {
        use crate::devices::{Device, FixedDevices};
        use sfx_ipc::install_status::{DeviceState, DeviceStatus, FilesStatus, VERSION};

        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        let mut fixture = Fixture::new("install-status");
        fixture.app = App::new(
            Service::new(fixture.locations.clone())
                .with_probe(Duration::from_millis(5))
                .with_devices(Arc::new(FixedDevices {
                    devices: vec![Device {
                        id: HYPERX.into(),
                        name: "HyperX Cloud 2".into(),
                    }],
                    default: None,
                })),
            fixture.locations.clone(),
            Autostart::at(&fixture.key, "system-audio-fx"),
            PathBuf::from(r"C:\x\sfx-tray.exe"),
        );
        let write = |events: u64, repaired_at: Option<u64>| {
            let status = StatusFile {
                version: VERSION,
                events,
                updated: 1000,
                moved: Vec::new(),
                audio_restarted: None,
                files: FilesStatus::Ok,
                devices: vec![DeviceStatus {
                    id: HYPERX.into(),
                    slot: "efx".into(),
                    state: DeviceState::Ok,
                    detail: None,
                    enhancements_off: false,
                    repaired_at,
                }],
            };
            fs::create_dir_all(fixture.locations.install_status.parent().unwrap()).unwrap();
            fs::write(&fixture.locations.install_status, status.to_json()).unwrap();
        };

        assert!(fixture.app.install_notices(1000).is_empty(), "no file yet");
        write(1, None);
        assert!(fixture.app.install_notices(1000).is_empty(), "first look");
        write(2, Some(1005));
        let lines = fixture.app.install_notices(1006);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("HyperX Cloud 2"), "{lines:?}");
        assert!(fixture.app.install_notices(1007).is_empty(), "told once");
        fs::write(&fixture.locations.install_status, "not json").unwrap();
        assert!(
            fixture.app.install_notices(1008).is_empty(),
            "unreadable is silence"
        );
    }

    #[test]
    fn a_followed_device_moves_its_tray_settings_once() {
        use crate::state::TrayState;
        use sfx_ipc::install_status::{FilesStatus, Moved, VERSION};
        const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
        const NEW: &str = "dfd03a1c-77cf-433c-beb7-d1432d5f06bb";
        let fixture = Fixture::new("moved");
        let mut state = TrayState::default();
        state.set_current_preset(HYPERX, "Flat");
        fs::create_dir_all(fixture.locations.tray.parent().unwrap()).unwrap();
        state.save(&fixture.locations.tray).unwrap();
        fs::create_dir_all(fixture.locations.install_status.parent().unwrap()).unwrap();
        let status = StatusFile {
            version: VERSION,
            events: 5,
            updated: 1000,
            files: FilesStatus::Ok,
            devices: Vec::new(),
            moved: vec![Moved {
                from: HYPERX.into(),
                to: NEW.into(),
                at: 990,
            }],
            audio_restarted: None,
        };
        fs::write(&fixture.locations.install_status, status.to_json()).unwrap();

        fixture.app.install_notices(1001);
        let after = TrayState::load(&fixture.locations.tray);
        assert_eq!(after.current_preset(NEW), Some("Flat"));
        assert_eq!(after.current_preset(HYPERX), None);
    }

    #[test]
    fn exit_is_exit() {
        let fixture = Fixture::new("exit");
        assert_eq!(fixture.app.perform(&Action::Exit).unwrap(), Outcome::Exit);
    }
}
