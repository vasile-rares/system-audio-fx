//! Rules per application (D-51, D-61): which rule an endpoint is under, and when a rule begins
//! and ends. Pure logic: no files, no Windows, and the clock is passed in, so the tests do not
//! wait.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use sfx_ipc::paths::normalize_endpoint_id;

use crate::state::Rule;

/// How long an application must be gone before its preset is taken back, so a pause in a game's
/// sound does not flip the preset (D-51).
pub const RETURN_DELAY: Duration = Duration::from_secs(3);

/// The exe file name of a rule or of a running program, the way they are compared.
pub fn app_key(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// The first rule, in list order, that wants this endpoint: it names an `app` that has a session
/// on it, and either names no `device` or names this one (D-51: the first in the list wins).
pub fn wanted<'a>(rules: &'a [Rule], endpoint: &str, apps: &[String]) -> Option<&'a Rule> {
    rules.iter().find(|rule| {
        let Some(app) = rule.app.as_deref() else {
            return false;
        };
        let on_this_endpoint = rule
            .device
            .as_deref()
            .is_none_or(|device| normalize_endpoint_id(device).as_deref() == Some(endpoint));
        on_this_endpoint && apps.iter().any(|running| *running == app_key(app))
    })
}

/// Can some rule want this endpoint? When not, nobody needs to ask Windows for its sessions.
pub fn may_apply(rules: &[Rule], endpoint: &str) -> bool {
    rules.iter().any(|rule| {
        rule.app.is_some()
            && rule
                .device
                .as_deref()
                .is_none_or(|device| normalize_endpoint_id(device).as_deref() == Some(endpoint))
    })
}

/// What the caller must do to an endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A rule begins: write its preset (and remember what was there).
    Begin { endpoint: String, preset: String },
    /// Another rule wins now: write its preset, keep what was remembered.
    Switch { endpoint: String, preset: String },
    /// The application has been gone long enough: put back what was there.
    End { endpoint: String },
}

#[derive(Debug)]
struct Live {
    preset: String,
    /// Since when nothing wants the endpoint any more; `None` while something does.
    gone_since: Option<Instant>,
}

/// Which endpoints are under a rule now.
#[derive(Debug, Default)]
pub struct Machine {
    live: HashMap<String, Live>,
}

impl Machine {
    /// A machine that finds some endpoints already under a rule: the tray was restarted while a
    /// game ran, or the game ended while it was off. They start as "gone", so they end after the
    /// delay unless the application is still there.
    pub fn resume(under_rule: impl IntoIterator<Item = (String, String)>, now: Instant) -> Self {
        Self {
            live: under_rule
                .into_iter()
                .map(|(endpoint, preset)| {
                    (
                        endpoint,
                        Live {
                            preset,
                            gone_since: Some(now),
                        },
                    )
                })
                .collect(),
        }
    }

    pub fn is_idle(&self) -> bool {
        self.live.is_empty()
    }

    /// One look. `wanted` is, for every managed endpoint, the preset of the rule that wants it
    /// (or `None`). An endpoint under a rule that is missing from `wanted` counts as unwanted:
    /// it was unplugged or is not managed any more.
    pub fn tick(&mut self, now: Instant, wanted: &BTreeMap<String, Option<String>>) -> Vec<Step> {
        let endpoints: BTreeSet<String> = wanted.keys().chain(self.live.keys()).cloned().collect();
        let mut steps = Vec::new();
        for endpoint in endpoints {
            let want = wanted.get(&endpoint).and_then(Option::as_deref);
            match (self.live.get_mut(&endpoint), want) {
                (None, Some(preset)) => {
                    self.live.insert(
                        endpoint.clone(),
                        Live {
                            preset: preset.to_string(),
                            gone_since: None,
                        },
                    );
                    steps.push(Step::Begin {
                        endpoint: endpoint.clone(),
                        preset: preset.to_string(),
                    });
                }
                (Some(live), Some(preset)) => {
                    live.gone_since = None;
                    if live.preset != preset {
                        live.preset = preset.to_string();
                        steps.push(Step::Switch {
                            endpoint: endpoint.clone(),
                            preset: preset.to_string(),
                        });
                    }
                }
                (Some(live), None) => match live.gone_since {
                    None => live.gone_since = Some(now),
                    Some(since) if now.duration_since(since) >= RETURN_DELAY => {
                        self.live.remove(&endpoint);
                        steps.push(Step::End {
                            endpoint: endpoint.clone(),
                        });
                    }
                    Some(_) => {}
                },
                (None, None) => {}
            }
        }
        steps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HYPERX: &str = "c9e83f64-f4fb-4f1d-bd20-5f7b69587fc7";
    const MONITOR: &str = "35393ece-fd95-4e26-a094-a91b634e9e10";

    fn rule(app: Option<&str>, device: Option<&str>, preset: &str) -> Rule {
        Rule {
            device: device.map(str::to_string),
            app: app.map(str::to_string),
            preset: preset.into(),
            name: None,
        }
    }

    fn apps(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    fn only(endpoint: &str, preset: Option<&str>) -> BTreeMap<String, Option<String>> {
        BTreeMap::from([(endpoint.to_string(), preset.map(str::to_string))])
    }

    #[test]
    fn a_rule_wants_an_endpoint_where_its_app_plays_whatever_the_case() {
        let rules = [rule(Some("Valorant.EXE"), None, "Game")];
        let found = wanted(&rules, HYPERX, &apps(&["spotify.exe", "valorant.exe"]));
        assert_eq!(found.map(|r| r.preset.as_str()), Some("Game"));
        assert!(wanted(&rules, HYPERX, &apps(&["spotify.exe"])).is_none());
    }

    #[test]
    fn a_rule_with_a_device_wants_only_that_endpoint() {
        let rules = [rule(
            Some("game.exe"),
            Some(&format!("{{{}}}", HYPERX.to_uppercase())),
            "G",
        )];
        assert!(wanted(&rules, HYPERX, &apps(&["game.exe"])).is_some());
        assert!(wanted(&rules, MONITOR, &apps(&["game.exe"])).is_none());
    }

    #[test]
    fn the_first_matching_rule_in_the_list_wins() {
        let rules = [
            rule(Some("chrome.exe"), None, "Web"),
            rule(Some("game.exe"), None, "Game"),
        ];
        let both = apps(&["game.exe", "chrome.exe"]);
        assert_eq!(wanted(&rules, HYPERX, &both).unwrap().preset, "Web");
    }

    #[test]
    fn rules_without_an_app_never_want_an_endpoint() {
        let rules = [rule(None, Some(HYPERX), "Start")];
        assert!(wanted(&rules, HYPERX, &apps(&["game.exe"])).is_none());
        assert!(!may_apply(&rules, HYPERX));
    }

    #[test]
    fn may_apply_says_when_nobody_needs_the_sessions() {
        let rules = [rule(Some("game.exe"), Some(HYPERX), "G")];
        assert!(may_apply(&rules, HYPERX));
        assert!(!may_apply(&rules, MONITOR));
        assert!(!may_apply(&[], HYPERX));
        assert!(may_apply(&[rule(Some("a.exe"), None, "G")], MONITOR));
    }

    #[test]
    fn a_rule_begins_when_its_app_appears_and_not_again_while_it_stays() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        assert!(machine.tick(t0, &only(HYPERX, None)).is_empty());
        assert_eq!(
            machine.tick(t0, &only(HYPERX, Some("Game"))),
            [Step::Begin {
                endpoint: HYPERX.into(),
                preset: "Game".into()
            }]
        );
        assert!(machine.tick(t0, &only(HYPERX, Some("Game"))).is_empty());
        assert!(!machine.is_idle());
    }

    #[test]
    fn the_preset_returns_only_after_the_delay() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        machine.tick(t0, &only(HYPERX, Some("Game")));

        assert!(
            machine.tick(t0, &only(HYPERX, None)).is_empty(),
            "the clock starts"
        );
        let almost = t0 + RETURN_DELAY - Duration::from_millis(1);
        assert!(machine.tick(almost, &only(HYPERX, None)).is_empty());
        assert_eq!(
            machine.tick(t0 + RETURN_DELAY, &only(HYPERX, None)),
            [Step::End {
                endpoint: HYPERX.into()
            }]
        );
        assert!(machine.is_idle());
    }

    #[test]
    fn a_pause_in_the_sound_shorter_than_the_delay_changes_nothing() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        machine.tick(t0, &only(HYPERX, Some("Game")));
        machine.tick(t0 + Duration::from_secs(10), &only(HYPERX, None));
        // The game is back after 2 s: no end, no new begin, and the clock starts over.
        let back = t0 + Duration::from_secs(12);
        assert!(machine.tick(back, &only(HYPERX, Some("Game"))).is_empty());
        machine.tick(back + Duration::from_secs(1), &only(HYPERX, None));
        assert!(
            machine
                .tick(
                    back + Duration::from_secs(1) + Duration::from_secs(2),
                    &only(HYPERX, None)
                )
                .is_empty(),
            "the delay counts from the new silence, not from the first"
        );
    }

    #[test]
    fn another_winning_rule_switches_the_preset_without_an_end() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        machine.tick(t0, &only(HYPERX, Some("Web")));
        assert_eq!(
            machine.tick(t0, &only(HYPERX, Some("Game"))),
            [Step::Switch {
                endpoint: HYPERX.into(),
                preset: "Game".into()
            }]
        );
    }

    #[test]
    fn each_endpoint_has_its_own_clock() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        let both = |h: Option<&str>, m: Option<&str>| {
            let mut wanted = only(HYPERX, h);
            wanted.extend(only(MONITOR, m));
            wanted
        };
        machine.tick(t0, &both(Some("Game"), Some("Game")));
        machine.tick(t0, &both(None, Some("Game")));
        let steps = machine.tick(t0 + RETURN_DELAY, &both(None, Some("Game")));
        assert_eq!(
            steps,
            [Step::End {
                endpoint: HYPERX.into()
            }]
        );
        assert!(!machine.is_idle(), "the monitor is still under its rule");
    }

    #[test]
    fn an_endpoint_that_vanished_from_the_list_ends_after_the_delay() {
        let t0 = Instant::now();
        let mut machine = Machine::default();
        machine.tick(t0, &only(HYPERX, Some("Game")));
        let nothing = BTreeMap::new();
        assert!(machine.tick(t0, &nothing).is_empty());
        assert_eq!(machine.tick(t0 + RETURN_DELAY, &nothing).len(), 1);
    }

    #[test]
    fn a_resumed_machine_ends_unless_the_app_is_still_there() {
        let t0 = Instant::now();
        let mut ended = Machine::resume([(HYPERX.to_string(), "Game".to_string())], t0);
        assert!(ended.tick(t0, &only(HYPERX, None)).is_empty());
        assert_eq!(ended.tick(t0 + RETURN_DELAY, &only(HYPERX, None)).len(), 1);

        let mut kept = Machine::resume([(HYPERX.to_string(), "Game".to_string())], t0);
        assert!(
            kept.tick(t0, &only(HYPERX, Some("Game"))).is_empty(),
            "the same rule: nothing to do, the base is kept"
        );
        assert!(
            kept.tick(t0 + RETURN_DELAY * 5, &only(HYPERX, Some("Game")))
                .is_empty()
        );
    }
}
