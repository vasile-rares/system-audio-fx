//! One look of the service: read `install.json`, observe the machine, repair, write the status.
//!
//! Generic over `System`, so the whole cycle is tested with `FakeSystem`; the service loop in
//! `daemon` only decides when to call `check`.

use std::path::PathBuf;

use sfx_ipc::files::write_atomic;
pub use sfx_ipc::log::Level;

use crate::config::InstallConfig;
use crate::limiter::RepairLimiter;
use crate::plan::{Action, Outcome, apply, plan};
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
    limiter: RepairLimiter,
    /// The last `install.json` that parsed; kept when a later one does not.
    config: InstallConfig,
    last_config_error: Option<String>,
    previous: Option<StatusFile>,
    last_write: u64,
}

impl<S: System> Checker<S> {
    /// Picks up the counter of an existing status file, so `events` keeps growing across restarts
    /// of the service and the tray never sees it go backwards.
    pub fn new(system: S, config_path: PathBuf, status_path: PathBuf) -> Self {
        let previous = std::fs::read_to_string(&status_path)
            .ok()
            .and_then(|text| StatusFile::parse(&text));
        Self {
            system,
            config_path,
            status_path,
            limiter: RepairLimiter::new(),
            config: InstallConfig::default(),
            last_config_error: None,
            previous,
            last_write: 0,
        }
    }

    /// `now` is unix seconds. Never fails: whatever goes wrong comes back as log lines.
    pub fn check(&mut self, now: u64) -> Vec<LogLine> {
        let mut log = Vec::new();
        self.reload_config(&mut log);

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

        let status = build_status(self.previous.as_ref(), &plan, &outcomes, now);
        self.note_changes(&status, &mut log);
        self.write_status(status, now, &mut log);
        log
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
                devices: vec![Device {
                    id: A.to_string(),
                    slot: Slot::Efx,
                    replace: false,
                    original: SlotValues::default(),
                }],
            };
            config.save(&dir.join("install.json")).unwrap();
            let checker = Checker::new(system, dir.join("install.json"), dir.join("status.json"));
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
        assert_eq!(status.events, 2);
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
        );
        again.check(2000);
        assert!(f.status().events > events);
    }
}
