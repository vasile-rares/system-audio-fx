//! The loop of the service (D-64): look once at the start, then again after every change under
//! `MMDevices\Audio\Render` (a debounce of 2 s after the first one) and, whatever happens, every
//! 5 minutes (every 5 seconds while a restart of the audio service is owed, D-72).

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use sfx_ipc::log::{Level, Logger};
use sfx_ipc::paths;

use crate::checker::Checker;
use crate::watcher::{Event, RegistryWatch, Wake, sleep_or_stop, wait};
use crate::winsys::WindowsSystem;

const CHECK_INTERVAL_MS: u32 = 5 * 60 * 1000;
const DEBOUNCE_MS: u32 = 2000;
/// While a restart of the audio service is held back (cooldown or limit), look this often.
const RESTART_POLL_MS: u32 = 5000;
const MAX_LOG_BYTES: u64 = 512 * 1024;

/// Where the service's lines go: `logs\install-service.log`, and the console too when it runs in
/// a terminal.
#[derive(Debug)]
pub struct Sink {
    logger: Logger,
    echo: bool,
}

impl Sink {
    pub fn new(echo: bool) -> Self {
        let path = paths::root().join("logs").join("install-service.log");
        Self {
            logger: Logger::new(path, MAX_LOG_BYTES),
            echo,
        }
    }

    pub fn line(&self, level: Level, text: &str) {
        if self.echo {
            println!("{} {text}", level.label());
        }
        self.logger.write(level, text);
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Runs until `stop` is set. `verbose` also logs why each look happened.
pub fn run(stop: &Event, sink: &Sink, verbose: bool) -> Result<()> {
    let system = WindowsSystem::machine();
    let watch = match system.render_key_for_watch().and_then(RegistryWatch::new) {
        Ok(watch) => Some(watch),
        Err(e) => {
            sink.line(
                Level::Warn,
                &format!("cannot watch the registry ({e}); looking every 5 minutes only"),
            );
            None
        }
    };
    let mut checker = Checker::new(
        system,
        paths::install_path(),
        paths::install_status_path(),
        paths::config_dir(),
    )
    .with_run_dir(paths::run_dir());
    sink.line(Level::Info, "the install service started");

    let mut wake = Wake::Timeout;
    loop {
        if verbose {
            sink.line(Level::Info, &format!("look ({wake:?})"));
        }
        for line in checker.check(unix_now()) {
            sink.line(line.level, &line.text);
        }

        let timeout = if checker.restart_pending() {
            RESTART_POLL_MS
        } else {
            CHECK_INTERVAL_MS
        };
        wake = wait(stop, watch.as_ref(), timeout);
        if wake == Wake::Registry {
            if sleep_or_stop(stop, DEBOUNCE_MS) {
                wake = Wake::Stop;
            } else if let Some(watch) = &watch
                && let Err(e) = watch.arm()
            {
                // Armed before the look, so a change during the look is not lost.
                sink.line(
                    Level::Warn,
                    &format!("cannot listen to the registry again: {e}"),
                );
            }
        }
        if wake == Wake::Stop {
            sink.line(Level::Info, "the install service stopped");
            return Ok(());
        }
    }
}
