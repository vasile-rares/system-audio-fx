use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::core::PCWSTR;

/// The log is cut back to nothing when it grows past this, so it never fills the disk.
const MAX_LOG_BYTES: u64 = 512 * 1024;

/// Records one lifecycle event: in the debugger output (DebugView) and in
/// `%ProgramData%\system-audio-fx\logs\apo.log`.
///
/// It allocates and does file I/O, so it is for lifecycle methods only (`Initialize`,
/// `LockForProcess`, ...), never for `APOProcess`. The folder is created by the registration
/// script, which also gives LocalService write access; if it is missing, nothing is written
/// to a file (the APO never creates folders itself).
pub fn debug(message: &str) {
    let line = format!("{} pid={} {message}", timestamp(), std::process::id());
    to_debugger(&line);
    to_file(&line);
}

fn to_debugger(line: &str) {
    let mut wide: Vec<u16> = "sfx-apo: ".encode_utf16().collect();
    wide.extend(line.encode_utf16());
    wide.push(0);
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    unsafe { OutputDebugStringW(PCWSTR(wide.as_ptr())) };
}

fn log_path() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("system-audio-fx").join("logs").join("apo.log")
}

fn to_file(line: &str) {
    let path = log_path();
    if !path.parent().is_some_and(|dir| dir.is_dir()) {
        return;
    }
    let too_big = std::fs::metadata(&path).is_ok_and(|meta| meta.len() > MAX_LOG_BYTES);
    let mut options = OpenOptions::new();
    if too_big {
        options.write(true).truncate(true);
    } else {
        options.append(true).create(true);
    }
    // A log that cannot be written must never disturb the audio.
    if let Ok(mut file) = options.open(path) {
        let _ = writeln!(file, "{line}");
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
