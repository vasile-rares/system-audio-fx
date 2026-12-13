use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::core::PCWSTR;

use crate::paths;

/// When the log grows past this it becomes `apo.log.1` (replacing the previous one) and a new
/// `apo.log` starts, so the logs never take more than about twice this on disk.
const MAX_LOG_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN ",
            Self::Info => "INFO ",
            Self::Debug => "DEBUG",
        }
    }
}

/// Something went wrong and the user would want to know (a config that cannot be loaded).
pub fn error(message: &str) {
    write(Level::Error, message);
}

/// Something was not done exactly as asked (a value limited, a reload that has to wait).
pub fn warn(message: &str) {
    write(Level::Warn, message);
}

/// A normal event worth a line: a config loaded, a stream stopped with its statistics.
pub fn info(message: &str) {
    write(Level::Info, message);
}

/// Lifecycle chatter of the COM methods: every format check, lock and unlock.
pub fn debug(message: &str) {
    write(Level::Debug, message);
}

/// Records one event: in the debugger output (DebugView) and in
/// `%ProgramData%\system-audio-fx\logs\apo.log`.
///
/// It allocates and does file I/O, so it is for lifecycle methods and the background thread
/// only, never for `APOProcess`. The folder is created by the registration script, which also
/// gives LocalService write access; if it is missing, nothing is written to a file (the APO
/// never creates folders itself).
fn write(level: Level, message: &str) {
    let line = format_line(level, &timestamp(), std::process::id(), message);
    to_debugger(&line);
    to_file(&line);
}

fn format_line(level: Level, timestamp: &str, pid: u32, message: &str) -> String {
    format!("{timestamp} {} pid={pid} {message}", level.label())
}

fn to_debugger(line: &str) {
    let mut wide: Vec<u16> = "sfx-apo: ".encode_utf16().collect();
    wide.extend(line.encode_utf16());
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    unsafe { OutputDebugStringW(PCWSTR(wide.as_ptr())) };
}

fn to_file(line: &str) {
    let path = paths::log_path();
    if !path.parent().is_some_and(Path::is_dir) {
        return;
    }
    rotate_if_big(&path);
    // A log that cannot be written must never disturb the audio.
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    if let Ok(mut file) = options.open(path) {
        let _ = writeln!(file, "{line}");
    }
}

/// `apo.log` -> `apo.log.1` once it is too big. A failed rename is ignored: the log then
/// simply keeps growing until the next try.
fn rotate_if_big(path: &Path) {
    if fs::metadata(path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES) {
        let mut older = path.as_os_str().to_owned();
        older.push(".1");
        let _ = fs::rename(path, older);
    }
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

    #[test]
    fn a_line_has_the_time_the_level_the_process_and_the_message() {
        assert_eq!(
            format_line(Level::Error, "2026-12-13 01:06:57.042Z", 77, "boom"),
            "2026-12-13 01:06:57.042Z ERROR pid=77 boom"
        );
        assert!(format_line(Level::Warn, "t", 1, "m").contains(" WARN  pid="));
    }

    #[test]
    fn a_big_log_becomes_the_older_log() {
        let dir = std::env::temp_dir().join(format!("sfx-apo-log-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("apo.log");
        let older = dir.join("apo.log.1");

        fs::write(&log, b"small").unwrap();
        rotate_if_big(&log);
        assert!(log.exists() && !older.exists(), "a small log is left alone");

        fs::write(&older, b"previous").unwrap();
        fs::write(&log, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        rotate_if_big(&log);
        assert!(!log.exists());
        assert_eq!(fs::metadata(&older).unwrap().len(), MAX_LOG_BYTES + 1);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn formats_the_epoch() {
        assert_eq!(format_utc(0, 0), "1970-01-01 00:00:00.000Z");
    }

    #[test]
    fn formats_a_known_date_and_time() {
        // 2026-12-13 01:06:57 UTC
        assert_eq!(format_utc(1_797_124_017, 42), "2026-12-13 01:06:57.042Z");
    }

    #[test]
    fn handles_a_leap_day() {
        // 2024-02-29 12:00:00 UTC
        assert_eq!(format_utc(1_709_208_000, 0), "2024-02-29 12:00:00.000Z");
    }
}
