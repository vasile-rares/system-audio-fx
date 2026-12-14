//! Where the APO finds its files. All of them are under `%ProgramData%\system-audio-fx`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static CONFIG_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

fn root() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("system-audio-fx")
}

/// The config file the APO reads: `%ProgramData%\system-audio-fx\config\config.json`.
pub fn config_path() -> PathBuf {
    CONFIG_OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| root().join("config").join("config.json"))
}

/// The memory-mapped file shared with the tray: `%ProgramData%\system-audio-fx\run\default.bin`
/// (D-46). The name is the endpoint's; until the APO learns its endpoint ID (M4 step 4) every
/// instance uses `default`.
pub fn live_path() -> PathBuf {
    live_path_for(CONFIG_OVERRIDE.get().map(PathBuf::as_path))
}

/// `live_path`, given the redirected config file of a test if there is one.
fn live_path_for(config_override: Option<&Path>) -> PathBuf {
    match config_override {
        Some(config) => config.with_file_name("live-default.bin"),
        None => root().join("run").join("default.bin"),
    }
}

/// `%ProgramData%\system-audio-fx\logs\apo.log`.
pub fn log_path() -> PathBuf {
    root().join("logs").join("apo.log")
}

/// Makes every APO created from now on read `path` instead of the real config file. For tests
/// that drive the APO through COM. Only the first call counts; returns whether this one did.
pub fn use_config_file(path: PathBuf) -> bool {
    CONFIG_OVERRIDE.set(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_paths_are_under_system_audio_fx() {
        let config = config_path();
        let log = log_path();
        assert!(
            config.ends_with(r"system-audio-fx\config\config.json"),
            "{config:?}"
        );
        assert!(log.ends_with(r"system-audio-fx\logs\apo.log"), "{log:?}");
        assert!(
            live_path().ends_with(r"system-audio-fx\run\default.bin"),
            "{:?}",
            live_path()
        );
    }

    #[test]
    fn a_test_config_file_moves_the_shared_file_next_to_it() {
        // Tests that redirect the config must never touch the real `ProgramData`.
        let live = live_path_for(Some(Path::new(r"C:\tmp\t1\config.json")));
        assert_eq!(live, Path::new(r"C:\tmp\t1\live-default.bin"));
    }
}
