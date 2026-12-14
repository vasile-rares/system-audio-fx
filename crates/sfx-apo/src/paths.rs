//! Where the APO finds its files. All of them are under `%ProgramData%\system-audio-fx`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static CONFIG_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();

fn root() -> PathBuf {
    sfx_ipc::paths::root()
}

/// The config file the APO reads: `%ProgramData%\system-audio-fx\config\config.json`.
pub fn config_path() -> PathBuf {
    CONFIG_OVERRIDE
        .get()
        .cloned()
        .unwrap_or_else(|| root().join("config").join("config.json"))
}

/// The memory-mapped file shared with the tray when the endpoint is unknown:
/// `%ProgramData%\system-audio-fx\run\default.bin` (D-46). An APO that learned its endpoint ID
/// uses `run\<endpoint-id>.bin` instead (`EndpointFiles`).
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

/// The files of one APO instance. The endpoint ID arrives in `Initialize`, after the object
/// exists, so the engine asks this object for the paths when the stream starts (D-49, D-60).
#[derive(Debug, Default)]
pub struct EndpointFiles {
    endpoint: OnceLock<String>,
}

impl EndpointFiles {
    /// Remembers the endpoint ID (from `endpoint::endpoint_id`). Only the first call counts.
    pub fn set_endpoint(&self, id: String) {
        let _ = self.endpoint.set(id);
    }

    pub fn endpoint(&self) -> Option<&str> {
        self.endpoint.get().map(String::as_str)
    }

    /// The config files, the first that exists wins: `config\<endpoint-id>.json`, then
    /// `config.json`. A test that redirected the config file never touches `ProgramData`, so it
    /// gets only that file.
    pub fn config_paths(&self) -> Vec<PathBuf> {
        match (CONFIG_OVERRIDE.get(), self.endpoint()) {
            (None, Some(id)) => vec![sfx_ipc::paths::endpoint_config_path(id), config_path()],
            _ => vec![config_path()],
        }
    }

    /// `run\<endpoint-id>.bin`, or `run\default.bin` when the endpoint is not known.
    pub fn live_path(&self) -> PathBuf {
        match (CONFIG_OVERRIDE.get(), self.endpoint()) {
            (None, Some(id)) => sfx_ipc::paths::live_path(id),
            _ => live_path(),
        }
    }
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
    fn the_class_id_is_the_one_the_tray_looks_for() {
        // `GUID`'s Debug form is the uppercase GUID without braces.
        assert_eq!(
            format!("{:?}", crate::com::CLSID_SFX_APO).to_ascii_lowercase(),
            sfx_ipc::paths::APO_CLSID
        );
    }

    #[test]
    fn without_an_endpoint_the_default_files_are_used() {
        let files = EndpointFiles::default();
        assert_eq!(files.endpoint(), None);
        assert_eq!(files.config_paths(), vec![config_path()]);
        assert_eq!(files.live_path(), live_path());
    }

    #[test]
    fn an_endpoint_has_its_own_files_and_the_default_as_fallback() {
        let files = EndpointFiles::default();
        files.set_endpoint("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into());
        let configs = files.config_paths();
        assert_eq!(configs.len(), 2);
        assert!(
            configs[0].ends_with(r"config\c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7.json"),
            "{configs:?}"
        );
        assert_eq!(configs[1], config_path());
        assert!(
            files
                .live_path()
                .ends_with(r"run\c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7.bin")
        );
    }

    #[test]
    fn only_the_first_endpoint_counts() {
        let files = EndpointFiles::default();
        files.set_endpoint("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".into());
        files.set_endpoint("35393ece-fd95-4e26-a094-a91b634e9e10".into());
        assert_eq!(
            files.endpoint(),
            Some("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7")
        );
    }

    #[test]
    fn a_test_config_file_moves_the_shared_file_next_to_it() {
        // Tests that redirect the config must never touch the real `ProgramData`.
        let live = live_path_for(Some(Path::new(r"C:\tmp\t1\config.json")));
        assert_eq!(live, Path::new(r"C:\tmp\t1\live-default.bin"));
    }
}
