//! Where the files and the pipe live. Everything is under `%ProgramData%\system-audio-fx`.

use std::path::PathBuf;

/// The pipe the tray listens on (D-48).
pub const PIPE_NAME: &str = r"\\.\pipe\system-audio-fx";

/// The APO's class ID (lowercase, no braces): what the registration writes under an endpoint's
/// `FxProperties`, and what the tray looks for to know which endpoints it manages (D-49).
pub const APO_CLSID: &str = "c2f56748-6e41-4ea0-be72-fb8c8ce9a401";

/// The endpoint name used by an APO that could not learn its endpoint ID (D-49, D-60).
pub const DEFAULT_ENDPOINT: &str = "default";

pub fn root() -> PathBuf {
    let base = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    base.join("system-audio-fx")
}

/// `%ProgramData%\system-audio-fx\config`.
pub fn config_dir() -> PathBuf {
    root().join("config")
}

/// `%ProgramData%\system-audio-fx\config\config.json`: the default for every endpoint that has
/// no file of its own.
pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

/// `config\<endpoint>.json`: the config of one endpoint (D-49). `endpoint` is the lowercase GUID
/// from `normalize_endpoint_id`.
pub fn endpoint_config_path(endpoint: &str) -> PathBuf {
    config_dir().join(format!("{endpoint}.json"))
}

/// An endpoint's ID the way every file name uses it: the GUID of its `MMDevices` key, lowercase,
/// without braces (D-60). `None` when `text` is not a GUID, so a name can never carry a path
/// separator into a file name.
pub fn normalize_endpoint_id(text: &str) -> Option<String> {
    let guid = text.trim().trim_start_matches('{').trim_end_matches('}');
    let groups: Vec<&str> = guid.split('-').collect();
    let shape = [8, 4, 4, 4, 12];
    let valid = groups.len() == shape.len()
        && groups
            .iter()
            .zip(shape)
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()));
    valid.then(|| guid.to_ascii_lowercase())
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

/// `%ProgramData%\system-audio-fx\install`: the install service's own folder. Only administrators
/// and SYSTEM may write in it (D-68); everybody may read.
pub fn install_dir() -> PathBuf {
    root().join("install")
}

/// `install\install.json`: the devices the install service manages (D-63).
pub fn install_path() -> PathBuf {
    install_dir().join("install.json")
}

/// `%ProgramData%\system-audio-fx\state`: what the install service tells the others. Only
/// administrators and SYSTEM write in it; everybody reads (D-69).
pub fn state_dir() -> PathBuf {
    root().join("state")
}

/// `state\install-status.json`: how every managed device stands, written by the install service
/// and read by the tray.
pub fn install_status_path() -> PathBuf {
    state_dir().join("install-status.json")
}

/// `%ProgramData%\system-audio-fx\backup`: registry exports made before a device is changed.
pub fn backup_dir() -> PathBuf {
    root().join("backup")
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
        assert!(install_path().ends_with(r"system-audio-fx\install\install.json"));
        assert!(backup_dir().ends_with(r"system-audio-fx\backup"));
        assert!(install_status_path().ends_with(r"system-audio-fx\state\install-status.json"));
    }

    #[test]
    fn an_endpoint_has_its_own_config_file_next_to_the_default() {
        let path = endpoint_config_path("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7");
        assert!(
            path.ends_with(r"system-audio-fx\config\c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7.json")
        );
        assert_eq!(path.parent(), config_path().parent());
    }

    #[test]
    fn an_endpoint_id_is_a_lowercase_guid_without_braces() {
        let want = Some("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7".to_string());
        assert_eq!(
            normalize_endpoint_id("{C9E83F64-F4FB-4F1D-BD20-5F7B69587FC7}"),
            want
        );
        assert_eq!(
            normalize_endpoint_id("c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7"),
            want
        );
        assert_eq!(
            normalize_endpoint_id("  {c9e83f64-F4FB-4f1d-bd20-5f7b69587fc7} "),
            want
        );
    }

    #[test]
    fn what_is_not_a_guid_is_not_an_endpoint_id() {
        for bad in [
            "",
            "default",
            "{0.0.0.00000000}.{c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7}",
            "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc",
            "c9e83f64-f4fb-4f1d-bd20-5f7b69587fcg",
            r"..\..\evil-0000-0000-0000-000000000000",
            "c9e83f64f4fb4f1dbd205f7b69587fc7",
        ] {
            assert_eq!(normalize_endpoint_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_pipe_name_is_a_local_pipe() {
        assert!(PIPE_NAME.starts_with(r"\\.\pipe\"));
    }
}
