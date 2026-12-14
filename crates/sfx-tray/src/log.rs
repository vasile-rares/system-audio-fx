//! The tray's log: `%ProgramData%\system-audio-fx\logs\tray.log`, rotated like `apo.log` (D-59).
//! The file writer is `sfx_ipc::log`; this module holds the one logger of the process.

use std::sync::OnceLock;

use sfx_ipc::log::{Level, Logger};

/// When the log grows past this it becomes `tray.log.1` and a new `tray.log` starts.
const MAX_LOG_BYTES: u64 = 512 * 1024;

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Starts logging to `%ProgramData%\system-audio-fx\logs\tray.log`.
pub fn init() {
    let path = sfx_ipc::paths::root().join("logs").join("tray.log");
    let _ = LOGGER.set(Logger::new(path, MAX_LOG_BYTES));
}

fn write(level: Level, message: &str) {
    if cfg!(debug_assertions) {
        eprintln!("{} {message}", level.label());
    }
    if let Some(logger) = LOGGER.get() {
        logger.write(level, message);
    }
}

pub fn error(message: &str) {
    write(Level::Error, message);
}

pub fn warn(message: &str) {
    write(Level::Warn, message);
}

pub fn info(message: &str) {
    write(Level::Info, message);
}
