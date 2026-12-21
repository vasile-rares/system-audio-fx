//! One look of the service: read `install.json`, observe the machine, repair, write the status.
//!
//! Generic over `System`, so the whole cycle is tested with `FakeSystem`; the service loop in
//! `daemon` only decides when to call `check`.

use std::fs;
use std::path::PathBuf;

use sfx_ipc::files::write_atomic;
pub use sfx_ipc::log::Level;
use sfx_ipc::own_config;
use sfx_ipc::paths::normalize_endpoint_id;

use crate::adopt::{Followed, SettingsMove, follow, learn_identities};
use crate::config::InstallConfig;
use crate::limiter::RepairLimiter;
use crate::plan::{Action, Outcome, apply, plan};
use crate::restart::{AudioRestart, Decision};
use crate::status::{DeviceState, StatusFile, build as build_status};
use crate::system::{System, observe};

/// A status file that is the same as the last one is still rewritten this often, so the tray can
/// tell a running service from a dead one by `updated`.
const REFRESH_SECS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub level: Level,
    pub text: String,
}

impl LogLine {
    fn new(level: Level, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
        }
    }
}

#[derive(Debug)]
pub struct Checker<S: System> {
    pub system: S,
    config_path: PathBuf,
    status_path: PathBuf,
    /// The folder with the `<guid>.json` effect settings that follow a device (D-71).
    settings_dir: PathBuf,
    limiter: RepairLimiter,
    /// The last `install.json` that parsed; kept when a later one does not.
    config: InstallConfig,
    last_config_error: Option<String>,
    previous: Option<StatusFile>,
    last_write: u64,
    /// Attempts that failed and were already said, so a look every 5 minutes does not repeat them.
    told_failures: Vec<String>,
    /// A restart of the audio service is owed after a repair (D-72).
    restart: AudioRestart,
    audio_restarted: Option<u64>,
    told_limited: bool,
    /// The folder with the `<guid>.bin` shared files; `None` means they are left alone.
    run_dir: Option<PathBuf>,
}

impl<S: System> Checker<S> {
    /// Picks up the counter of an existing status file, so `events` keeps growing across restarts
    /// of the service and the tray never sees it go backwards.
    pub fn new(
        system: S,
        config_path: PathBuf,
        status_path: PathBuf,
        settings_dir: PathBuf,
    ) -> Self {
        let previous = std::fs::read_to_string(&status_path)
            .ok()
            .and_then(|text| StatusFile::parse(&text));
        let audio_restarted = previous.as_ref().and_then(|p| p.audio_restarted);
        Self {
            system,
            config_path,
            status_path,
            settings_dir,
            limiter: RepairLimiter::new(),
            config: InstallConfig::default(),
            last_config_error: None,
            previous,
            last_write: 0,
            told_failures: Vec::new(),
            restart: AudioRestart::new(),
            audio_restarted,
            told_limited: false,
            run_dir: None,
        }
    }

    /// Makes every look delete the `<guid>.bin` files of endpoints that are gone from the registry
    /// (D-73).
    pub fn with_run_dir(mut self, run_dir: PathBuf) -> Self {
        self.run_dir = Some(run_dir);
        self
    }

    /// The service should look again in a few seconds, not in 5 minutes: a restart is waiting.
    pub fn restart_pending(&self) -> bool {
        self.restart.pending()
    }

    /// `now` is unix seconds. Never fails: whatever goes wrong comes back as log lines.
    pub fn check(&mut self, now: u64) -> Vec<LogLine> {
        let mut log = Vec::new();
        self.reload_config(&mut log);
        self.follow_devices(now, &mut log);
        self.ensure_own_configs(&mut log);

        let observed = match observe(&self.system, &self.config) {
            Ok(observed) => observed,
            Err(e) => {
                log.push(LogLine::new(
                    Level::Error,
                    format!("cannot look at the machine: {e}"),
                ));
                return log;
            }
        };
        let mut plan = plan(&self.config, &observed);
        plan.limit(&mut self.limiter, now);
        let outcomes = apply(&plan, &mut self.system);
        for outcome in &outcomes {
            log.push(describe_outcome(outcome));
        }
        if outcomes.iter().any(|o| o.result.is_ok()) {
            self.restart.want();
        }

        let status = build_status(
            self.previous.as_ref(),
            &plan,
            &outcomes,
            &self.config.moved,
            self.audio_restarted,
            now,
        );
        self.note_changes(&status, &mut log);
        self.write_status(status, now, &mut log);
        self.remove_stale_run_files(&mut log);
        self.restart_audio_if_due(now, &mut log);
        log
    }

    /// Deletes `run\<guid>.bin` of endpoints that no longer exist in the registry and that are not in
    /// `install.json` either (a managed device that is only unplugged keeps its file). A file that
    /// is still open somewhere cannot be deleted; it stays until a later look. Nothing is deleted
    /// when the registry lists no endpoint at all, which is more likely a failed read than an
    /// empty machine.
    fn remove_stale_run_files(&self, log: &mut Vec<LogLine>) {
        let Some(dir) = &self.run_dir else { return };
        let Ok(endpoints) = self.system.render_endpoints() else {
            return;
        };
        if endpoints.is_empty() {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut removed = 0;
        for path in entries.flatten().map(|e| e.path()) {
            let Some(id) = (path.extension().is_some_and(|e| e == "bin"))
                .then(|| path.file_stem()?.to_str().and_then(normalize_endpoint_id))
                .flatten()
            else {
                continue; // `default.bin` and anything else that is not an endpoint's file
            };
            let known = endpoints.contains(&id) || self.config.devices.iter().any(|d| d.id == id);
            if !known && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        if removed > 0 {
            log.push(LogLine::new(
                Level::Info,
                format!("removed {removed} shared file(s) of endpoints that are gone"),
            ));
        }
    }

    /// Restarts the Windows Audio service once a repair is owed and the limit allows it (D-72). The
    /// status of the repair is already written, so the tray learns of it before the sound stops.
    fn restart_audio_if_due(&mut self, now: u64, log: &mut Vec<LogLine>) {
        match self.restart.poll(now) {
            Decision::Nothing | Decision::Wait => {}
            Decision::Limited => {
                if !self.told_limited {
                    self.told_limited = true;
                    log.push(LogLine::new(
                        Level::Warn,
                        "the audio service was restarted 3 times in 10 minutes; \
                         the next restart waits, `device repair --restart-audio` does it now",
                    ));
                }
            }
            Decision::Restart => {
                self.told_limited = false;
                log.push(LogLine::new(
                    Level::Info,
                    "restarting the Windows Audio service to apply the repair",
                ));
                self.restart.tried(now);
                match self.system.restart_audio() {
                    Ok(()) => {
                        self.audio_restarted = Some(now);
                        log.push(LogLine::new(
                            Level::Info,
                            "the Windows Audio service is running again",
                        ));
                        self.write_restart_news(now, log);
                    }
                    Err(e) => log.push(LogLine::new(
                        Level::Error,
                        format!("could not restart the Windows Audio service: {e}"),
                    )),
                }
            }
        }
    }

    /// Writes the status again with the time of the restart, as a new event.
    fn write_restart_news(&mut self, now: u64, log: &mut Vec<LogLine>) {
        let Some(mut status) = self.previous.clone() else {
            return;
        };
        status.audio_restarted = self.audio_restarted;
        status.updated = now;
        status.events += 1;
        self.write_status(status, now, log);
    }

    /// Learns the identity of new devices and follows the ones whose endpoint was replaced by a
    /// driver update (D-71). Saves `install.json` when it changed; never while the file on disk is
    /// broken (the list in memory is then an old one, and writing it would destroy the owner's file).
    fn follow_devices(&mut self, now: u64, log: &mut Vec<LogLine>) {
        if self.last_config_error.is_some() {
            return;
        }
        let mut changed = learn_identities(&mut self.config, &self.system);
        match follow(&mut self.config, &mut self.system, &self.settings_dir, now) {
            Ok(followed) => {
                for item in followed {
                    match item {
                        Followed::Done {
                            from,
                            to,
                            slot,
                            settings,
                        } => {
                            changed = true;
                            self.restart.want();
                            log.push(LogLine::new(
                                Level::Info,
                                format!(
                                    "{from} has a new endpoint {to}: registered the {slot} slot there{}",
                                    describe_settings(&settings)
                                ),
                            ));
                        }
                        Followed::Failed { from, to, why } => {
                            let key = format!("{from}>{to}");
                            if !self.told_failures.contains(&key) {
                                self.told_failures.push(key);
                                log.push(LogLine::new(
                                    Level::Warn,
                                    format!("{from} seems to be {to} now, but: {why}"),
                                ));
                            }
                        }
                    }
                }
            }
            Err(e) => log.push(LogLine::new(
                Level::Warn,
                format!("cannot look for new endpoints: {e}"),
            )),
        }
        changed |= self.config.prune_moved(now);
        if changed && let Err(e) = self.config.save(&self.config_path) {
            log.push(LogLine::new(
                Level::Error,
                format!("cannot write {}: {e}", self.config_path.display()),
            ));
        }
    }

    /// Gives every managed device the config file of its own (D-87): the ones registered before
    /// that rule, and the ones whose file somebody deleted. After `follow_devices`, so a device
    /// that moved to a new endpoint has taken its file along first.
    fn ensure_own_configs(&mut self, log: &mut Vec<LogLine>) {
        for device in &self.config.devices {
            match own_config::ensure(&self.settings_dir, &device.id) {
                Ok(true) => log.push(LogLine::new(
                    Level::Info,
                    format!("{}: made its own config file", device.id),
                )),
                Ok(false) => {}
                Err(e) => {
                    let key = format!("own-config {}: {e}", device.id);
                    if !self.told_failures.contains(&key) {
                        self.told_failures.push(key);
                        log.push(LogLine::new(
                            Level::Warn,
                            format!("{}: cannot make its own config file: {e}", device.id),
                        ));
                    }
                }
            }
        }
    }

    fn reload_config(&mut self, log: &mut Vec<LogLine>) {
        match InstallConfig::load(&self.config_path) {
            Ok(config) => {
                if self.last_config_error.take().is_some() {
                    log.push(LogLine::new(Level::Info, "install.json is valid again"));
                }
                if config != self.config {
                    log.push(LogLine::new(
                        Level::Info,
                        format!("managing {} device(s)", config.devices.len()),
                    ));
                }
                self.config = config;
            }
            Err(e) => {
                let text = e.to_string();
                if self.last_config_error.as_deref() != Some(text.as_str()) {
                    log.push(LogLine::new(
                        Level::Warn,
                        format!("{text}; keeping the last good list"),
                    ));
                }
                self.last_config_error = Some(text);
            }
        }
    }

    /// One line for every device whose state changed since the last look (not for every look).
    fn note_changes(&self, status: &StatusFile, log: &mut Vec<LogLine>) {
        for device in &status.devices {
            let before = self
                .previous
                .as_ref()
                .and_then(|p| p.devices.iter().find(|d| d.id == device.id));
            let changed = before.is_none_or(|b| {
                b.state != device.state || b.enhancements_off != device.enhancements_off
            });
            if !changed || device.state == DeviceState::Repaired {
                continue; // a repair already has its own line
            }
            let level = match device.state {
                DeviceState::Ok => Level::Info,
                _ => Level::Warn,
            };
            let detail = device.detail.as_deref().unwrap_or("");
            let enhancements = if device.enhancements_off {
                " (audio enhancements are off)"
            } else {
                ""
            };
            log.push(LogLine::new(
                level,
                format!("{}: {:?} {detail}{enhancements}", device.id, device.state),
            ));
        }
    }

    fn write_status(&mut self, status: StatusFile, now: u64, log: &mut Vec<LogLine>) {
        let news = self.previous.as_ref().is_none_or(|p| !p.same_news(&status));
        let stale = now.saturating_sub(self.last_write) >= REFRESH_SECS;
        if !news && !stale {
            return;
        }
        match write_atomic(&self.status_path, &status.to_json()) {
            Ok(()) => self.last_write = now,
            Err(e) => log.push(LogLine::new(
                Level::Error,
                format!("cannot write {}: {e}", self.status_path.display()),
            )),
        }
        self.previous = Some(status);
    }
}

fn describe_settings(settings: &SettingsMove) -> String {
    match settings {
        SettingsMove::Moved => "; its effect settings moved with it".to_string(),
        SettingsMove::NothingToMove => String::new(),
        SettingsMove::NewHasItsOwn => {
            "; the new endpoint already had effect settings, the old ones stay where they are"
                .to_string()
        }
        SettingsMove::Failed(why) => format!("; could not move its effect settings: {why}"),
    }
}

fn describe_outcome(outcome: &Outcome) -> LogLine {
    let what = match &outcome.action {
        Action::RestoreDll => "the DLL".to_string(),
        Action::WriteComClass => "the COM class".to_string(),
        Action::WriteApoClass => "the APO description".to_string(),
        Action::SetSlot { id, slot } => format!("the {slot} slot of {id}"),
    };
    match &outcome.result {
        Ok(()) => LogLine::new(Level::Info, format!("repaired {what}")),
        Err(e) => LogLine::new(Level::Error, format!("could not repair {what}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Device;
    use crate::fake::FakeSystem;
    use crate::limiter::MAX_REPAIRS;
    use crate::slot::{Slot, SlotValues};
    use crate::system::DllState;
    use std::fs;

    const A: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";

    struct Fixture {
        dir: PathBuf,
        checker: Checker<FakeSystem>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-install-checker-tests")
                .join(format!("{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let mut system = FakeSystem::default();
            system
                .endpoint(A)
                .slots
                .insert(Slot::Efx, SlotValues::ours());
            let config = InstallConfig {
                version: 1,
                moved: Vec::new(),
                devices: vec![Device {
                    id: A.to_string(),
                    slot: Slot::Efx,
                    replace: false,
                    original: SlotValues::default(),
                    identity: None,
                }],
            };
            config.save(&dir.join("install.json")).unwrap();
            let checker = Checker::new(
                system,
                dir.join("install.json"),
                dir.join("status.json"),
                dir.join("config"),
            );
            Self { dir, checker }
        }

        fn status(&self) -> StatusFile {
            StatusFile::parse(&fs::read_to_string(self.dir.join("status.json")).unwrap()).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn texts(log: &[LogLine]) -> String {
        log.iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_healthy_machine_writes_a_status_and_changes_nothing() {
        let mut f = Fixture::new("healthy");
        let log = f.checker.check(1000);
        assert!(f.checker.system.writes.is_empty());
        assert!(texts(&log).contains("managing 1 device"), "{}", texts(&log));
        let status = f.status();
        assert_eq!(status.events, 1);
        assert_eq!(status.devices[0].state, DeviceState::Ok);
    }

    #[test]
    fn a_driver_update_is_repaired_and_told() {
        let mut f = Fixture::new("repair");
        f.checker.check(1000);
        f.checker.system.driver_update(A);

        let log = f.checker.check(1010);
        assert!(
            texts(&log).contains("repaired the efx slot"),
            "{}",
            texts(&log)
        );
        assert!(
            f.checker
                .system
                .read_slot(A, Slot::Efx)
                .unwrap()
                .is_registered()
        );
        let status = f.status();
        assert_eq!(status.devices[0].state, DeviceState::Repaired);
        assert_eq!(status.devices[0].repaired_at, Some(1010));
        assert_eq!(status.events, 3, "the repair, then the restart");
        assert_eq!(status.audio_restarted, Some(1010));
        assert_eq!(f.checker.system.audio_restarts, 1);
        assert!(texts(&log).contains("restarting the Windows Audio service"));
    }

    const GONE: &str = "dfd03a1c-77cf-433c-beb7-d1432d5f06bb";
    const OTHER: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

    fn run_files(f: &Fixture) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(f.dir.join("run"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn with_run_files(name: &str) -> Fixture {
        let mut f = Fixture::new(name);
        let run = f.dir.join("run");
        fs::create_dir_all(&run).unwrap();
        for file in [
            format!("{A}.bin"),
            format!("{GONE}.bin"),
            format!("{OTHER}.bin"),
            "default.bin".to_string(),
            "notes.txt".to_string(),
        ] {
            fs::write(run.join(file), "x").unwrap();
        }
        f.checker.system.endpoint(OTHER); // exists, not managed
        f.checker.run_dir = Some(run);
        f
    }

    #[test]
    fn the_shared_files_of_vanished_endpoints_are_deleted_and_nothing_else() {
        let mut f = with_run_files("run-clean");
        let log = f.checker.check(1000);
        assert_eq!(
            run_files(&f),
            vec![
                format!("{OTHER}.bin"),
                format!("{A}.bin"),
                "default.bin".to_string(),
                "notes.txt".to_string()
            ]
        );
        assert!(
            texts(&log).contains("removed 1 shared file"),
            "{}",
            texts(&log)
        );
        // Quiet afterwards.
        assert!(!texts(&f.checker.check(1100)).contains("shared file"));
    }

    #[test]
    fn a_managed_device_that_is_only_unplugged_keeps_its_file() {
        let mut f = with_run_files("run-keep-managed");
        f.checker.system.endpoints.remove(A); // gone from the registry, still in install.json
        f.checker.check(1000);
        assert!(run_files(&f).contains(&format!("{A}.bin")));
    }

    #[test]
    fn nothing_is_deleted_when_the_registry_lists_no_endpoint() {
        let mut f = with_run_files("run-empty-list");
        f.checker.system.endpoints.clear();
        f.checker.check(1000);
        assert_eq!(run_files(&f).len(), 5);
    }

    #[test]
    fn a_checker_without_a_run_folder_deletes_nothing() {
        let mut f = Fixture::new("run-none");
        let run = f.dir.join("run");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join(format!("{GONE}.bin")), "x").unwrap();
        f.checker.check(1000);
        assert_eq!(fs::read_dir(&run).unwrap().count(), 1);
    }

    #[test]
    fn a_healthy_machine_never_restarts_the_audio_service() {
        let mut f = Fixture::new("no-restart");
        f.checker.check(1000);
        f.checker.check(1100);
        assert_eq!(f.checker.system.audio_restarts, 0);
        assert_eq!(f.status().audio_restarted, None);
        assert!(!f.checker.restart_pending());
    }

    #[test]
    fn a_second_repair_soon_after_waits_for_the_cooldown_and_then_restarts() {
        use crate::restart::COOLDOWN_SECS;
        let mut f = Fixture::new("cooldown");
        f.checker.check(1000);
        f.checker.system.driver_update(A);
        f.checker.check(1010);
        assert_eq!(f.checker.system.audio_restarts, 1);

        f.checker.system.driver_update(A);
        f.checker.check(1015);
        assert_eq!(f.checker.system.audio_restarts, 1, "too soon");
        assert!(f.checker.restart_pending(), "the service looks again soon");

        f.checker.check(1010 + COOLDOWN_SECS);
        assert_eq!(f.checker.system.audio_restarts, 2);
        assert!(!f.checker.restart_pending());
        assert_eq!(f.status().audio_restarted, Some(1010 + COOLDOWN_SECS));
    }

    #[test]
    fn a_restart_that_fails_is_said_and_not_tried_in_a_loop() {
        let mut f = Fixture::new("restart-fails");
        f.checker.check(1000);
        f.checker.system.fail_audio_restart = true;
        f.checker.system.driver_update(A);

        let log = f.checker.check(1010);
        assert!(
            texts(&log).contains("could not restart the Windows Audio service"),
            "{}",
            texts(&log)
        );
        assert_eq!(f.status().audio_restarted, None);
        assert_eq!(f.status().devices[0].state, DeviceState::Repaired);
        assert!(!f.checker.restart_pending(), "no retry by itself");
    }

    #[test]
    fn the_time_of_the_last_restart_survives_a_restart_of_the_service() {
        let mut f = Fixture::new("restart-kept");
        f.checker.check(1000);
        f.checker.system.driver_update(A);
        f.checker.check(1010);

        let again = Checker::new(
            FakeSystem::default(),
            f.dir.join("install.json"),
            f.dir.join("status.json"),
            f.dir.join("config"),
        );
        assert_eq!(again.audio_restarted, Some(1010));
    }

    #[test]
    fn a_quiet_look_does_not_touch_the_file_until_it_is_a_minute_old() {
        let mut f = Fixture::new("quiet");
        f.checker.check(1000);
        let first = fs::read_to_string(f.dir.join("status.json")).unwrap();
        f.checker.check(1010);
        assert_eq!(
            fs::read_to_string(f.dir.join("status.json")).unwrap(),
            first
        );
        f.checker.check(1000 + REFRESH_SECS);
        let status = f.status();
        assert_eq!(status.updated, 1000 + REFRESH_SECS);
        assert_eq!(status.events, 1);
    }

    #[test]
    fn a_driver_that_keeps_undoing_it_ends_in_a_conflict() {
        let mut f = Fixture::new("conflict");
        f.checker.check(1000);
        for i in 0..MAX_REPAIRS as u64 {
            f.checker.system.driver_update(A);
            f.checker.check(1010 + i * 10);
        }
        f.checker.system.driver_update(A);
        let writes = f.checker.system.writes.len();
        let log = f.checker.check(1100);
        assert_eq!(f.checker.system.writes.len(), writes, "no fourth repair");
        assert_eq!(f.status().devices[0].state, DeviceState::Conflict);
        assert!(texts(&log).contains("Conflict"), "{}", texts(&log));
    }

    #[test]
    fn a_broken_install_json_keeps_the_last_good_list_and_is_said_once() {
        let mut f = Fixture::new("broken");
        f.checker.check(1000);
        fs::write(f.dir.join("install.json"), "{ not json").unwrap();
        f.checker.system.driver_update(A);

        let log = f.checker.check(1010);
        assert!(
            texts(&log).contains("keeping the last good list"),
            "{}",
            texts(&log)
        );
        // The old list still works: the device was repaired.
        assert_eq!(f.status().devices[0].state, DeviceState::Repaired);

        let again = f.checker.check(1020);
        assert!(!texts(&again).contains("keeping the last good list"));
    }

    #[test]
    fn a_missing_install_json_means_nothing_is_managed() {
        let mut f = Fixture::new("none");
        fs::remove_file(f.dir.join("install.json")).unwrap();
        let log = f.checker.check(1000);
        assert!(log.iter().all(|l| l.level != Level::Error));
        assert!(f.status().devices.is_empty());
    }

    #[test]
    fn a_lost_dll_is_restored_and_a_failed_repair_is_an_error_line() {
        let mut f = Fixture::new("dll");
        f.checker.system.dll = DllState::Missing;
        let log = f.checker.check(1000);
        assert!(texts(&log).contains("repaired the DLL"), "{}", texts(&log));

        f.checker.system.dll = DllState::Missing;
        f.checker.system.fail_writes = true;
        let log = f.checker.check(1100);
        assert!(
            log.iter().any(|l| l.level == Level::Error),
            "{}",
            texts(&log)
        );
        assert_eq!(f.status().files, crate::status::FilesStatus::Failed);
    }

    #[test]
    fn the_counter_goes_on_after_a_restart_of_the_service() {
        let mut f = Fixture::new("restart");
        f.checker.check(1000);
        f.checker.system.driver_update(A);
        f.checker.check(1010);
        let events = f.status().events;

        let mut system = FakeSystem::default();
        system
            .endpoint(A)
            .slots
            .insert(Slot::Efx, SlotValues::ours());
        let mut again = Checker::new(
            system,
            f.dir.join("install.json"),
            f.dir.join("status.json"),
            f.dir.join("config"),
        );
        again.check(2000);
        assert!(f.status().events > events);
    }

    const NEW: &str = "dfd03a1c-77cf-433c-beb7-d1432d5f06bb";
    const USB: &str = r"{1}.USB\VID_0951&PID_16A4&MI_00\7&3321D09B&0&0000";

    fn identity() -> crate::config::Identity {
        crate::config::Identity {
            adapter: USB.to_string(),
            name: "HyperX Cloud 2".to_string(),
        }
    }

    #[test]
    fn a_new_endpoint_from_a_driver_update_is_followed_and_told() {
        let mut f = Fixture::new("follow");
        f.checker.system.endpoint(A).identity = Some(identity());
        f.checker.check(1000);
        let saved = InstallConfig::load(&f.dir.join("install.json")).unwrap();
        assert_eq!(
            saved.devices[0].identity,
            Some(identity()),
            "learned and saved"
        );

        fs::create_dir_all(f.dir.join("config")).unwrap();
        fs::write(f.dir.join("config").join(format!("{A}.json")), "{}").unwrap();
        f.checker.system.endpoints.remove(A);
        f.checker.system.endpoint(NEW).identity = Some(identity());
        f.checker
            .system
            .put_foreign(NEW, Slot::Efx, "{11111111-2222-3333-4444-555555555555}");
        let mut saved = saved;
        saved.devices[0].replace = true;
        saved.save(&f.dir.join("install.json")).unwrap();

        let log = f.checker.check(1100);
        assert!(texts(&log).contains("new endpoint"), "{}", texts(&log));
        let status = f.status();
        assert_eq!(status.devices.len(), 1);
        assert_eq!(status.devices[0].id, NEW);
        assert_eq!(status.devices[0].state, DeviceState::Ok);
        assert_eq!(status.moved.len(), 1);
        assert_eq!(
            (status.moved[0].from.as_str(), status.moved[0].to.as_str()),
            (A, NEW)
        );
        assert!(status.events > 1);
        assert_eq!(
            f.checker.system.audio_restarts, 1,
            "the follow needs a restart too"
        );
        let saved = InstallConfig::load(&f.dir.join("install.json")).unwrap();
        assert_eq!(saved.devices[0].id, NEW);
        assert!(f.dir.join("config").join(format!("{NEW}.json")).exists());
        assert!(!f.dir.join("config").join(format!("{A}.json")).exists());

        // A look later nothing new happens, and the move stays in the status for the tray.
        f.checker.check(1200);
        assert_eq!(f.status().moved.len(), 1);
        assert_eq!(f.status().events, status.events);
    }

    #[test]
    fn a_broken_install_json_is_never_overwritten_by_a_follow() {
        let mut f = Fixture::new("broken-follow");
        f.checker.system.endpoint(A).identity = Some(identity());
        f.checker.check(1000);
        fs::write(f.dir.join("install.json"), "{ not json").unwrap();
        f.checker.check(1100);
        assert_eq!(
            fs::read_to_string(f.dir.join("install.json")).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn a_managed_device_gets_its_own_config_file_as_a_copy_of_the_shared_one() {
        let mut f = Fixture::new("own-config");
        let config = f.dir.join("config");
        fs::create_dir_all(&config).unwrap();
        let shared = r#"{ "version": 1, "chain": [] }"#;
        fs::write(config.join("config.json"), shared).unwrap();

        let log = f.checker.check(1000);
        assert!(
            texts(&log).contains("made its own config file"),
            "{}",
            texts(&log)
        );
        let own = config.join(format!("{A}.json"));
        assert_eq!(fs::read_to_string(&own).unwrap(), shared);

        // Edited by the owner, it is never touched again; deleted, it comes back.
        fs::write(&own, "mine").unwrap();
        let log = f.checker.check(1100);
        assert!(!texts(&log).contains("own config"), "{}", texts(&log));
        assert_eq!(fs::read_to_string(&own).unwrap(), "mine");
        fs::remove_file(&own).unwrap();
        f.checker.check(1200);
        assert_eq!(fs::read_to_string(&own).unwrap(), shared);
    }

    #[test]
    fn a_followed_device_keeps_its_own_file_and_no_extra_one_is_made_for_the_old_id() {
        let mut f = Fixture::new("follow-own");
        f.checker.system.endpoint(A).identity = Some(identity());
        f.checker.check(1000);
        let config = f.dir.join("config");
        fs::write(config.join(format!("{A}.json")), "tuned").unwrap();
        f.checker.system.endpoints.remove(A);
        f.checker.system.endpoint(NEW).identity = Some(identity());
        f.checker
            .system
            .put_foreign(NEW, Slot::Efx, "{11111111-2222-3333-4444-555555555555}");
        let mut saved = InstallConfig::load(&f.dir.join("install.json")).unwrap();
        saved.devices[0].replace = true;
        saved.save(&f.dir.join("install.json")).unwrap();

        f.checker.check(1100);
        assert_eq!(
            fs::read_to_string(config.join(format!("{NEW}.json"))).unwrap(),
            "tuned"
        );
        assert!(!config.join(format!("{A}.json")).exists());
    }
}
