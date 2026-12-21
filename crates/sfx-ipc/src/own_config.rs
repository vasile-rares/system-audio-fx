//! The config file every managed device owns (D-87).
//!
//! A device's file `config\<guid>.json` is made when the device is registered, so no device
//! depends on the shared `config.json` afterwards. The first content is a copy of `config.json`
//! (the sound the device already had while it followed it), or an empty chain when there is none.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::Path;

use crate::files::write_atomic;

/// A config that changes nothing: used when there is no usable `config.json` to copy.
pub const EMPTY_CONFIG: &str = "{\n  \"version\": 1,\n  \"chain\": []\n}\n";

/// What a device's own file starts with: the text of `config.json` in `dir`, if it is a JSON
/// object with a `version`; else `EMPTY_CONFIG`. This only guards against copying garbage; the
/// engine does the real parsing.
pub fn starting_text(dir: &Path) -> String {
    fs::read_to_string(dir.join("config.json"))
        .ok()
        .filter(|text| {
            serde_json::from_str::<serde_json::Value>(text)
                .is_ok_and(|value| value.get("version").is_some())
        })
        .unwrap_or_else(|| EMPTY_CONFIG.to_string())
}

/// Makes `dir\<id>.json` if it does not exist. `true` when it made it. A file that is already
/// there is never touched, also not when it is made at the same moment by somebody else: the text
/// goes to a temporary file and is linked in, which fails if the target exists.
pub fn ensure(dir: &Path, id: &str) -> io::Result<bool> {
    let path = dir.join(format!("{id}.json"));
    if path.exists() {
        return Ok(false);
    }
    let mut name: OsString = path.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let temp = path.with_file_name(name);
    write_atomic(&temp, &starting_text(dir))?;
    let linked = fs::hard_link(&temp, &path);
    let _ = fs::remove_file(&temp);
    match linked {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Gives the device's file the starting text again, replacing what it held. `true` when there was
/// a file before.
pub fn reset(dir: &Path, id: &str) -> io::Result<bool> {
    let path = dir.join(format!("{id}.json"));
    let existed = path.exists();
    write_atomic(&path, &starting_text(dir))?;
    Ok(existed)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const SHARED: &str = r#"{ "version": 1, "chain": [ { "type": "preamp", "gain_db": -3 } ] }"#;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir()
            .join("sfx-ipc-own-config-tests")
            .join(format!("{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(dir: &Path) -> String {
        fs::read_to_string(dir.join(format!("{ID}.json"))).unwrap()
    }

    #[test]
    fn the_new_file_is_a_copy_of_the_shared_one() {
        let dir = temp("copy");
        fs::write(dir.join("config.json"), SHARED).unwrap();
        assert!(ensure(&dir, ID).unwrap());
        assert_eq!(read(&dir), SHARED);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "no temporary file");
    }

    #[test]
    fn without_a_usable_shared_file_the_chain_starts_empty() {
        let dir = temp("empty");
        assert!(ensure(&dir, ID).unwrap());
        assert_eq!(read(&dir), EMPTY_CONFIG);

        let dir = temp("garbage");
        fs::write(dir.join("config.json"), "not json {").unwrap();
        ensure(&dir, ID).unwrap();
        assert_eq!(read(&dir), EMPTY_CONFIG);

        let dir = temp("no-version");
        fs::write(dir.join("config.json"), r#"{"chain": []}"#).unwrap();
        ensure(&dir, ID).unwrap();
        assert_eq!(read(&dir), EMPTY_CONFIG);
    }

    #[test]
    fn a_file_that_is_there_is_left_alone() {
        let dir = temp("there");
        fs::write(dir.join("config.json"), SHARED).unwrap();
        fs::write(dir.join(format!("{ID}.json")), "mine").unwrap();
        assert!(!ensure(&dir, ID).unwrap());
        assert_eq!(read(&dir), "mine");
    }

    #[test]
    fn the_empty_config_is_a_valid_json_with_a_version_and_a_chain() {
        let value: serde_json::Value = serde_json::from_str(EMPTY_CONFIG).unwrap();
        assert_eq!(value["version"], 1);
        assert!(value["chain"].as_array().unwrap().is_empty());
    }

    #[test]
    fn reset_replaces_the_file_and_says_whether_there_was_one() {
        let dir = temp("reset");
        fs::write(dir.join("config.json"), SHARED).unwrap();
        assert!(!reset(&dir, ID).unwrap());
        assert_eq!(read(&dir), SHARED);
        fs::write(dir.join(format!("{ID}.json")), "changed").unwrap();
        assert!(reset(&dir, ID).unwrap());
        assert_eq!(read(&dir), SHARED);
    }
}
