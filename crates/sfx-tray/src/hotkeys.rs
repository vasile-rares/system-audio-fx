//! Global keyboard shortcuts (D-62): which ones `tray.json` asks for, what each one means, and
//! how `next` / `previous` walk the presets. Pure: registering them with Windows is `gui`.

use std::str::FromStr;

use global_hotkey::hotkey::HotKey;

use crate::state::Hotkey;

/// What a shortcut does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Preset(String),
    Next,
    Previous,
}

/// A shortcut that can be registered.
#[derive(Debug, Clone)]
pub struct Bound {
    pub hotkey: HotKey,
    /// As written in `tray.json`, for the log.
    pub keys: String,
    pub command: Command,
    pub device: Option<String>,
}

/// What an entry of `tray.json` means, or why it means nothing.
pub fn command_of(entry: &Hotkey) -> Result<Command, String> {
    match (&entry.preset, entry.action.as_deref()) {
        (Some(name), None) => Ok(Command::Preset(name.clone())),
        (None, Some(action)) => match action.trim().to_ascii_lowercase().as_str() {
            "next" => Ok(Command::Next),
            "previous" => Ok(Command::Previous),
            other => Err(format!("action {other:?} is not `next` or `previous`")),
        },
        (None, None) => Err("it has neither a `preset` nor an `action`".into()),
        (Some(_), Some(_)) => Err("it has both a `preset` and an `action`".into()),
    }
}

/// The shortcuts that can be registered, and one line for the log per entry that cannot: bad
/// keys, no meaning, or the same keys as an earlier entry (the first one wins, like the rules).
pub fn parse(entries: &[Hotkey]) -> (Vec<Bound>, Vec<String>) {
    let mut bound: Vec<Bound> = Vec::new();
    let mut problems = Vec::new();
    for entry in entries {
        let keys = &entry.keys;
        let hotkey = match HotKey::from_str(keys) {
            Ok(hotkey) => hotkey,
            Err(error) => {
                problems.push(format!("hotkey {keys:?}: not understood: {error}"));
                continue;
            }
        };
        let command = match command_of(entry) {
            Ok(command) => command,
            Err(why) => {
                problems.push(format!("hotkey {keys:?}: {why}"));
                continue;
            }
        };
        if bound
            .iter()
            .any(|earlier| earlier.hotkey.id() == hotkey.id())
        {
            problems.push(format!(
                "hotkey {keys:?}: the same keys are used above; ignored"
            ));
            continue;
        }
        bound.push(Bound {
            hotkey,
            keys: keys.clone(),
            command,
            device: entry.device.clone(),
        });
    }
    (bound, problems)
}

/// The preset after (or before) `current` in `names`, going round. Without a current one (or
/// when it is not in the list) `next` gives the first and `previous` the last.
pub fn cycle<'a>(names: &'a [String], current: Option<&str>, forward: bool) -> Option<&'a String> {
    if names.is_empty() {
        return None;
    }
    let position = current.and_then(|name| names.iter().position(|n| n == name));
    let index = match (position, forward) {
        (Some(at), true) => (at + 1) % names.len(),
        (Some(at), false) => (at + names.len() - 1) % names.len(),
        (None, true) => 0,
        (None, false) => names.len() - 1,
    };
    names.get(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(keys: &str, preset: Option<&str>, action: Option<&str>) -> Hotkey {
        Hotkey {
            keys: keys.into(),
            preset: preset.map(str::to_string),
            action: action.map(str::to_string),
            device: None,
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| (*n).to_string()).collect()
    }

    #[test]
    fn a_shortcut_means_a_preset_or_next_or_previous() {
        assert_eq!(
            command_of(&entry("F1", Some("Flat"), None)),
            Ok(Command::Preset("Flat".into()))
        );
        assert_eq!(
            command_of(&entry("F1", None, Some("Next"))),
            Ok(Command::Next)
        );
        assert_eq!(
            command_of(&entry("F1", None, Some(" previous "))),
            Ok(Command::Previous)
        );
        assert!(command_of(&entry("F1", None, Some("louder"))).is_err());
        assert!(command_of(&entry("F1", None, None)).is_err());
        assert!(command_of(&entry("F1", Some("Flat"), Some("next"))).is_err());
    }

    #[test]
    fn good_entries_are_bound_and_bad_ones_say_why_without_stopping_the_rest() {
        let entries = [
            entry("Ctrl+Alt+1", Some("Flat"), None),
            entry("Ctrl+Alt+nonsense", Some("Flat"), None),
            entry("Ctrl+Alt+2", None, None),
            entry("ctrl+alt+1", None, Some("next")),
            entry("Ctrl+Alt+Right", None, Some("next")),
        ];
        let (bound, problems) = parse(&entries);
        let keys: Vec<_> = bound.iter().map(|b| b.keys.as_str()).collect();
        assert_eq!(keys, ["Ctrl+Alt+1", "Ctrl+Alt+Right"]);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("not understood"), "{problems:?}");
        assert!(problems[1].contains("neither"), "{problems:?}");
        assert!(problems[2].contains("used above"), "{problems:?}");
    }

    #[test]
    fn no_entries_bind_nothing() {
        let (bound, problems) = parse(&[]);
        assert!(bound.is_empty() && problems.is_empty());
    }

    #[test]
    fn next_and_previous_go_round_the_list() {
        let list = names(&["A", "B", "C"]);
        assert_eq!(cycle(&list, Some("A"), true).map(String::as_str), Some("B"));
        assert_eq!(cycle(&list, Some("C"), true).map(String::as_str), Some("A"));
        assert_eq!(
            cycle(&list, Some("A"), false).map(String::as_str),
            Some("C")
        );
        assert_eq!(
            cycle(&list, Some("C"), false).map(String::as_str),
            Some("B")
        );
    }

    #[test]
    fn without_a_current_preset_next_is_the_first_and_previous_the_last() {
        let list = names(&["A", "B", "C"]);
        assert_eq!(cycle(&list, None, true).map(String::as_str), Some("A"));
        assert_eq!(cycle(&list, None, false).map(String::as_str), Some("C"));
        assert_eq!(
            cycle(&list, Some("Gone"), true).map(String::as_str),
            Some("A")
        );
        assert!(cycle(&[], Some("A"), true).is_none());
    }
}
