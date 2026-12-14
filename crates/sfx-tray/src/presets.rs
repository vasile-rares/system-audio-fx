//! The presets folder (D-50, D-58): one `<name>.json` per preset, in the config format.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sfx_engine::Config;
use thiserror::Error;

use crate::files::write_atomic;

const MAX_NAME_CHARS: usize = 64;

/// Names Windows keeps for devices; a file called `con.json` is not a file.
const RESERVED: [&str; 4] = ["con", "prn", "aux", "nul"];

/// The presets written on the first start (D-58). They carry node ids, so they can be moved
/// live.
const BUNDLED: [(&str, &str); 3] = [
    ("Flat", include_str!("../presets/Flat.json")),
    ("Bass boost", include_str!("../presets/Bass boost.json")),
    ("Vocal", include_str!("../presets/Vocal.json")),
];

#[derive(Debug, Error)]
pub enum PresetError {
    #[error("{0}")]
    BadName(String),
    #[error("no such preset")]
    NotFound,
    #[error("the preset is not a valid config: {0}")]
    Bad(String),
    #[error("a preset of that name exists (use force to replace it)")]
    Exists,
    #[error("file error: {0}")]
    Io(#[from] io::Error),
}

/// A name that is safe as a file name: letters, digits, spaces, `-` and `_`, 64 characters at
/// most, no space at either end, and not a device name of Windows.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("a name is 1 to {MAX_NAME_CHARS} characters"));
    }
    if name.starts_with(' ') || name.ends_with(' ') {
        return Err("a name does not start or end with a space".into());
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
    {
        return Err("a name has letters, digits, spaces, '-' and '_' only".into());
    }
    let lower = name.to_lowercase();
    let numbered = |prefix: &str| {
        lower
            .strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.chars().all(|c| ('1'..='9').contains(&c)))
    };
    if RESERVED.contains(&lower.as_str()) || numbered("com") || numbered("lpt") {
        return Err("that name is reserved by Windows".into());
    }
    Ok(())
}

/// A file of the presets folder.
#[derive(Debug)]
pub struct Listed {
    pub name: String,
    /// The config it holds, or why it is not one.
    pub parsed: Result<Config, String>,
}

#[derive(Debug, Clone)]
pub struct PresetStore {
    dir: PathBuf,
}

impl PresetStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.json"))
    }

    /// Every `<name>.json` with a usable name, sorted by name without regard to case. A
    /// missing folder lists nothing.
    pub fn list(&self) -> Vec<Listed> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut listed: Vec<Listed> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path.extension()? != "json" {
                    return None;
                }
                let name = path.file_stem()?.to_str()?.to_string();
                check_name(&name).ok()?;
                let parsed = fs::read_to_string(&path)
                    .map_err(|e| e.to_string())
                    .and_then(|text| Config::parse(&text).map_err(|e| e.to_string()));
                Some(Listed { name, parsed })
            })
            .collect();
        listed.sort_by_key(|preset| preset.name.to_lowercase());
        listed
    }

    /// The text of a preset, as it is in the file, and what it parses to.
    pub fn read(&self, name: &str) -> Result<(String, Config), PresetError> {
        check_name(name).map_err(PresetError::BadName)?;
        let text = fs::read_to_string(self.file(name)).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => PresetError::NotFound,
            _ => PresetError::Io(e),
        })?;
        let config = Config::parse(&text).map_err(|e| PresetError::Bad(e.to_string()))?;
        Ok((text, config))
    }

    /// Writes a preset. Replaces an existing one only with `force`.
    pub fn write(&self, name: &str, text: &str, force: bool) -> Result<(), PresetError> {
        check_name(name).map_err(PresetError::BadName)?;
        if !force && self.file(name).exists() {
            return Err(PresetError::Exists);
        }
        Config::parse(text).map_err(|e| PresetError::Bad(e.to_string()))?;
        write_atomic(&self.file(name), text)?;
        Ok(())
    }

    /// On the first start, when the folder does not exist yet, writes the bundled presets.
    /// Returns whether it did. From then on the files are the owner's.
    pub fn install_defaults(&self) -> io::Result<bool> {
        if self.dir.exists() {
            return Ok(false);
        }
        fs::create_dir_all(&self.dir)?;
        for (name, text) in BUNDLED {
            write_atomic(&self.file(name), text)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const SMALL: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -3 } ] }"#;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-tray-presets-tests")
                .join(format!("{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn store(&self) -> PresetStore {
            PresetStore::new(self.0.join("presets"))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn plain_names_are_allowed() {
        for name in ["Flat", "Bass boost", "my-preset_2", "Muzică"] {
            assert!(check_name(name).is_ok(), "{name}");
        }
    }

    #[test]
    fn names_that_could_leave_the_folder_or_confuse_windows_are_refused() {
        let too_long = "a".repeat(65);
        for name in [
            "", " ", " lead", "trail ", "a/b", "a\\b", "..", "a.b", "con", "NUL", "com1", "x:y",
            "a*", &too_long,
        ] {
            assert!(check_name(name).is_err(), "{name:?}");
        }
        assert!(check_name(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn the_list_is_sorted_without_regard_to_case_and_ignores_other_files() {
        let temp = Temp::new("list");
        let store = temp.store();
        store.write("beta", SMALL, false).unwrap();
        store.write("Alpha", SMALL, false).unwrap();
        store.write("gamma", SMALL, false).unwrap();
        fs::write(store.dir().join("notes.txt"), "x").unwrap();
        fs::write(store.dir().join("odd.name.json"), SMALL).unwrap();
        let names: Vec<String> = store.list().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Alpha", "beta", "gamma"]);
    }

    #[test]
    fn a_missing_folder_lists_nothing() {
        let temp = Temp::new("nofolder");
        assert!(temp.store().list().is_empty());
    }

    #[test]
    fn a_file_that_does_not_parse_is_listed_with_the_reason() {
        let temp = Temp::new("bad");
        let store = temp.store();
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(store.dir().join("Broken.json"), "{ nope").unwrap();
        let listed = store.list();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Broken");
        assert!(listed[0].parsed.is_err());
    }

    #[test]
    fn read_gives_the_text_and_the_parsed_config() {
        let temp = Temp::new("read");
        let store = temp.store();
        store.write("Mine", SMALL, false).unwrap();
        let (text, config) = store.read("Mine").unwrap();
        assert_eq!(text, SMALL);
        assert_eq!(config, sfx_engine::Config::parse(SMALL).unwrap());
    }

    #[test]
    fn read_tells_a_missing_preset_from_a_broken_one_and_a_bad_name() {
        let temp = Temp::new("read-errors");
        let store = temp.store();
        fs::create_dir_all(store.dir()).unwrap();
        fs::write(store.dir().join("Broken.json"), "{ nope").unwrap();
        assert!(matches!(store.read("Nothing"), Err(PresetError::NotFound)));
        assert!(matches!(store.read("Broken"), Err(PresetError::Bad(_))));
        assert!(matches!(store.read("../x"), Err(PresetError::BadName(_))));
    }

    #[test]
    fn write_refuses_to_replace_without_force() {
        let temp = Temp::new("write");
        let store = temp.store();
        store.write("Mine", SMALL, false).unwrap();
        assert!(matches!(
            store.write("Mine", "{}", false),
            Err(PresetError::Exists)
        ));
        assert_eq!(store.read("Mine").unwrap().0, SMALL);
        let other = SMALL.replace("-3", "-4");
        store.write("Mine", &other, true).unwrap();
        assert_eq!(store.read("Mine").unwrap().0, other);
    }

    #[test]
    fn first_start_writes_the_bundled_presets_and_they_are_good() {
        let temp = Temp::new("defaults");
        let store = temp.store();
        assert!(store.install_defaults().unwrap());
        let listed = store.list();
        let names: Vec<&str> = listed.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Bass boost", "Flat", "Vocal"]);
        for preset in &listed {
            let config = preset.parsed.as_ref().unwrap();
            assert!(
                config.live_paths().contains(&"pre.gain_db".to_string()),
                "{}",
                preset.name
            );
        }
    }

    #[test]
    fn the_bundled_presets_are_not_written_again() {
        let temp = Temp::new("defaults-twice");
        let store = temp.store();
        assert!(store.install_defaults().unwrap());
        fs::remove_file(store.dir().join("Vocal.json")).unwrap();
        assert!(!store.install_defaults().unwrap());
        assert_eq!(store.list().len(), 2);
    }

    #[test]
    fn an_existing_empty_folder_is_left_empty() {
        let temp = Temp::new("defaults-empty");
        let store = temp.store();
        fs::create_dir_all(store.dir()).unwrap();
        assert!(!store.install_defaults().unwrap());
        assert!(store.list().is_empty());
    }
}
