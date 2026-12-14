//! Where the files and the pipe live. Everything is under `%ProgramData%\system-audio-fx`.

use std::path::PathBuf;

/// The pipe the tray listens on (D-48).
pub const PIPE_NAME: &str = r"\\.\pipe\system-audio-fx";

/// The endpoint name used until the APO learns its endpoint ID (M4 step 4).
pub const DEFAULT_ENDPOINT: &str = "default";

pub fn root() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("system-audio-fx")
}

/// `%ProgramData%\system-audio-fx\config\config.json`.
pub fn config_path() -> PathBuf {
    root().join("config").join("config.json")
}

/// `%ProgramData%\system-audio-fx\run`: the shared files of the running engines.
pub fn run_dir() -> PathBuf {
    root().join("run")
}

/// `%ProgramData%\system-audio-fx\presets`: one `<name>.json` per preset (D-50).
pub fn presets_dir() -> PathBuf {
    root().join("presets")
}

/// `%ProgramData%\system-audio-fx\tray.json`: the tray's own settings (D-58).
pub fn tray_path() -> PathBuf {
    root().join("tray.json")
}

/// `run\<endpoint>.bin`.
pub fn live_path(endpoint: &str) -> PathBuf {
    run_dir().join(format!("{endpoint}.bin"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_under_system_audio_fx() {
        assert!(config_path().ends_with(r"system-audio-fx\config\config.json"));
        assert!(live_path("default").ends_with(r"system-audio-fx\run\default.bin"));
        assert!(run_dir().ends_with(r"system-audio-fx\run"));
        assert!(presets_dir().ends_with(r"system-audio-fx\presets"));
        assert!(tray_path().ends_with(r"system-audio-fx\tray.json"));
    }

    #[test]
    fn the_pipe_name_is_a_local_pipe() {
        assert!(PIPE_NAME.starts_with(r"\\.\pipe\"));
    }
}
