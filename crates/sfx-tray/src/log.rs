//! The tray's log: `%ProgramData%\system-audio-fx\logs\tray.log`, rotated like `apo.log` (D-59).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

/// When the log grows past this it becomes `tray.log.1` and a new `tray.log` starts.
const MAX_LOG_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN ",
            Self::Info => "INFO ",
        }
    }
}

#[derive(Debug)]
pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
}

impl Logger {
    pub fn new(path: PathBuf, max_bytes: u64) -> Self {
        Self { path, max_bytes }
    }

    /// Appends one line. A log that cannot be written is lost, never an error: the tray must
    /// keep serving.
    pub fn write(&self, level: Level, message: &str) {
        let line = format_line(level, &timestamp(), message);
        if let Some(folder) = self.path.parent() {
            let _ = fs::create_dir_all(folder);
        }
        self.rotate_if_big();
        if let Ok(mut file) = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    fn rotate_if_big(&self) {
        if fs::metadata(&self.path).is_ok_and(|meta| meta.len() > self.max_bytes) {
            let mut older = self.path.as_os_str().to_owned();
            older.push(".1");
            let _ = fs::rename(&self.path, older);
        }
    }
}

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

fn format_line(level: Level, timestamp: &str, message: &str) -> String {
    format!("{timestamp} {} {message}", level.label())
}

fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(now.as_secs(), now.subsec_millis())
}

/// `2026-12-13 01:06:57.123Z` (UTC) from seconds since 1970.
fn format_utc(secs: u64, millis: u32) -> String {
    let (year, month, day) = civil_from_days(secs / 86_400);
    let in_day = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}.{millis:03}Z",
        in_day / 3600,
        in_day % 3600 / 60,
        in_day % 60
    )
}

/// Calendar date from days since 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("sfx-tray-log-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_line_has_the_time_the_level_and_the_message() {
        assert_eq!(
            format_line(Level::Error, "2026-12-13 01:06:57.042Z", "boom"),
            "2026-12-13 01:06:57.042Z ERROR boom"
        );
        assert_eq!(format_line(Level::Warn, "t", "m"), "t WARN  m");
    }

    #[test]
    fn lines_are_appended_and_the_folder_is_made() {
        let dir = temp("append");
        let logger = Logger::new(dir.join("logs").join("tray.log"), 1024);
        logger.write(Level::Info, "one");
        logger.write(Level::Warn, "two");
        let text = fs::read_to_string(dir.join("logs").join("tray.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" INFO  one"), "{text}");
        assert!(lines[1].ends_with(" WARN  two"), "{text}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_big_log_becomes_the_older_log() {
        let dir = temp("rotate");
        let path = dir.join("tray.log");
        let logger = Logger::new(path.clone(), 100);
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, vec![b'x'; 101]).unwrap();
        logger.write(Level::Info, "fresh");
        assert_eq!(fs::metadata(dir.join("tray.log.1")).unwrap().len(), 101);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("fresh"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_that_cannot_be_written_is_not_an_error() {
        // A file where the folder should be.
        let dir = temp("blocked");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("logs"), "not a folder").unwrap();
        Logger::new(dir.join("logs").join("tray.log"), 1024).write(Level::Info, "lost");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_a_known_date_and_time() {
        assert_eq!(format_utc(0, 0), "1970-01-01 00:00:00.000Z");
        assert_eq!(format_utc(1_797_124_017, 42), "2026-12-13 01:06:57.042Z");
        assert_eq!(format_utc(1_709_208_000, 0), "2024-02-29 12:00:00.000Z");
    }
}
