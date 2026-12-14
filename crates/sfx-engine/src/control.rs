//! The control-thread side of live parameters (D-47): keeps the config from the file, the live
//! values on top of it, and works out what the audio thread must be told when one moves.
//!
//! Nothing here touches the audio thread or any file: the caller reads the config, feeds this
//! the live values, and sends what comes out through a `GraphSender`.

use std::collections::HashMap;

use crate::compile::Plan;
use crate::config::{Band, Node};
use crate::{Change, Compiled, Config, StreamConfig};

/// What the audio thread must be told after the live values moved.
#[derive(Debug)]
pub enum Update {
    /// Nothing differs from what the audio thread already runs.
    Nothing,
    /// Only values moved: send these prepared changes, in this order.
    Changes(Vec<Change>),
    /// The nodes themselves changed: send this graph.
    Rebuild(Compiled),
}

#[derive(Debug, Clone, Copy)]
enum Field {
    Freq,
    Gain,
    Q,
}

/// What a parameter path points at in the config.
#[derive(Debug, Clone, Copy)]
enum Target {
    PreampGain {
        node: usize,
    },
    Balance {
        node: usize,
    },
    Band {
        node: usize,
        band: usize,
        field: Field,
    },
}

impl Target {
    fn set(self, config: &mut Config, value: f32) {
        match (self, config.chain.get_mut(self.node())) {
            (Self::PreampGain { .. }, Some(Node::Preamp { gain_db, .. })) => *gain_db = value,
            (Self::Balance { .. }, Some(Node::Balance { balance, .. })) => *balance = value,
            (Self::Band { band, field, .. }, Some(Node::Eq { bands, .. })) => {
                if let Some(band) = bands.get_mut(band) {
                    set_band_field(band, field, value);
                }
            }
            _ => {}
        }
    }

    fn node(self) -> usize {
        match self {
            Self::PreampGain { node } | Self::Balance { node } | Self::Band { node, .. } => node,
        }
    }
}

fn set_band_field(band: &mut Band, field: Field, value: f32) {
    match (band, field) {
        (
            Band::Peaking { freq, .. }
            | Band::LowShelf { freq, .. }
            | Band::HighShelf { freq, .. }
            | Band::LowPass { freq, .. }
            | Band::HighPass { freq, .. },
            Field::Freq,
        ) => *freq = value,
        (
            Band::Peaking { gain_db, .. }
            | Band::LowShelf { gain_db, .. }
            | Band::HighShelf { gain_db, .. },
            Field::Gain,
        ) => *gain_db = value,
        (
            Band::Peaking { q, .. } | Band::LowPass { q, .. } | Band::HighPass { q, .. },
            Field::Q,
        ) => *q = value,
        _ => {}
    }
}

/// Every parameter of a node with an id that can be moved live, by its path: `<id>.gain_db`
/// for a preamp, `<id>.balance`, and `<id>.band<N>.freq`, `.gain_db` and `.q` for an EQ band
/// (counting from 0, and only the fields that band type has).
fn sorted_paths(targets: &HashMap<String, Target>) -> Vec<String> {
    let mut paths: Vec<String> = targets.keys().cloned().collect();
    paths.sort();
    paths
}

impl Config {
    /// The paths of the parameters of this config that can be moved live, sorted: the
    /// `id`-named nodes only (see `Controller`). The tray uses it to validate `set`.
    pub fn live_paths(&self) -> Vec<String> {
        sorted_paths(&targets_of(self))
    }

    /// A copy with `values` (parameter path and value) laid over it, as the engine hears it
    /// while they are live. Paths this config does not have and numbers that are not finite
    /// are skipped. The tray uses it to save the sound it plays.
    #[must_use]
    pub fn with_values(&self, values: &[(String, f32)]) -> Config {
        let overlay: HashMap<String, f32> = values
            .iter()
            .filter(|(_, value)| value.is_finite())
            .cloned()
            .collect();
        effective(self, &targets_of(self), &overlay)
    }
}

fn targets_of(config: &Config) -> HashMap<String, Target> {
    let mut targets = HashMap::new();
    for (node, entry) in config.chain.iter().enumerate() {
        let Some(id) = entry.id() else { continue };
        match entry {
            Node::Preamp { .. } => {
                targets.insert(format!("{id}.gain_db"), Target::PreampGain { node });
            }
            Node::Balance { .. } => {
                targets.insert(format!("{id}.balance"), Target::Balance { node });
            }
            Node::Eq { bands, .. } => {
                for (band, kind) in bands.iter().enumerate() {
                    let (has_gain, has_q) = match kind {
                        Band::Peaking { .. } => (true, true),
                        Band::LowShelf { .. } | Band::HighShelf { .. } => (true, false),
                        Band::LowPass { .. } | Band::HighPass { .. } => (false, true),
                    };
                    let mut add = |name: &str, field| {
                        targets.insert(
                            format!("{id}.band{band}.{name}"),
                            Target::Band { node, band, field },
                        );
                    };
                    add("freq", Field::Freq);
                    if has_gain {
                        add("gain_db", Field::Gain);
                    }
                    if has_q {
                        add("q", Field::Q);
                    }
                }
            }
        }
    }
    targets
}

/// The config from the file with the live values laid over it.
fn effective(
    base: &Config,
    targets: &HashMap<String, Target>,
    overlay: &HashMap<String, f32>,
) -> Config {
    let mut config = base.clone();
    for (path, value) in overlay {
        if let Some(target) = targets.get(path) {
            target.set(&mut config, *value);
        }
    }
    config
}

/// Keeps the file's config and the live values apart and works out what changed. Control
/// thread only; the caller owns the `GraphSender` and passes on what `update` returns.
#[derive(Debug)]
pub struct Controller {
    stream: StreamConfig,
    base: Option<Config>,
    targets: HashMap<String, Target>,
    overlay: HashMap<String, f32>,
    /// What the audio thread runs, or will run once the queue has been emptied.
    plan: Option<Plan>,
    dirty: bool,
    resync: bool,
}

impl Controller {
    pub fn new(stream: StreamConfig) -> Self {
        Self {
            stream,
            base: None,
            targets: HashMap::new(),
            overlay: HashMap::new(),
            plan: None,
            dirty: false,
            resync: false,
        }
    }

    /// A new config from the file. Returns the graph to send, built with the live values
    /// still on top.
    pub fn set_base(&mut self, config: Config) -> Compiled {
        self.targets = targets_of(&config);
        let plan = effective(&config, &self.targets, &self.overlay).plan(self.stream);
        let compiled = plan.compile();
        self.plan = Some(plan);
        self.base = Some(config);
        self.dirty = false;
        self.resync = false;
        compiled
    }

    /// The paths of the parameters that can be moved live, sorted.
    pub fn paths(&self) -> Vec<String> {
        sorted_paths(&self.targets)
    }

    /// Lays a live value over the config. `false` (and nothing stored) for a path that does
    /// not exist and for a value that is not a number. Takes effect at the next `update`.
    pub fn set_live(&mut self, path: &str, value: f32) -> bool {
        if !value.is_finite() || !self.targets.contains_key(path) {
            return false;
        }
        self.overlay.insert(path.to_string(), value);
        self.dirty = true;
        true
    }

    /// Forgets every live value: the file's config shows again.
    pub fn drop_overlay(&mut self) {
        if !self.overlay.is_empty() {
            self.overlay.clear();
            self.dirty = true;
        }
    }

    /// Call when something this returned could not be delivered: the next `update` then
    /// returns a whole graph, which makes up for whatever was lost.
    pub fn resync(&mut self) {
        self.resync = true;
    }

    /// What the audio thread must be told now, given the live values set since the last call.
    /// Not for the audio thread: it may compile a graph.
    pub fn update(&mut self) -> Update {
        let Some(base) = &self.base else {
            return Update::Nothing;
        };
        if !self.dirty && !self.resync {
            return Update::Nothing;
        }
        let newer = effective(base, &self.targets, &self.overlay).plan(self.stream);
        let changes = match (self.resync, &self.plan) {
            (false, Some(older)) => older.diff(&newer),
            _ => None,
        };
        let update = match changes {
            Some(changes) if changes.is_empty() => Update::Nothing,
            Some(changes) => Update::Changes(changes),
            None => Update::Rebuild(newer.compile()),
        };
        self.plan = Some(newer);
        self.dirty = false;
        self.resync = false;
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ParamChange};

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };

    const NAMED: &str = r#"{ "version": 1, "headroom": "off", "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -3 },
        { "type": "eq", "id": "eq", "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 1 },
            { "type": "low_pass", "freq": 16000 } ] },
        { "type": "balance", "id": "bal", "balance": 0.25 },
        { "type": "preamp", "gain_db": -1 }
    ] }"#;

    fn controller(text: &str) -> Controller {
        let mut controller = Controller::new(STEREO_48K);
        controller.set_base(Config::parse(text).unwrap());
        controller
    }

    fn changes(update: Update) -> Vec<Change> {
        match update {
            Update::Changes(changes) => changes,
            other => panic!("expected changes, got {other:?}"),
        }
    }

    #[test]
    fn values_laid_over_a_config_land_on_their_paths() {
        let config = Config::parse(NAMED).unwrap();
        let laid = config.with_values(&[
            ("pre.gain_db".to_string(), -9.0),
            ("eq.band0.gain_db".to_string(), 2.5),
            ("bal.balance".to_string(), -0.5),
            ("nope.gain_db".to_string(), 1.0),
        ]);
        assert_eq!(
            laid.to_json(),
            Config::parse(
                r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "id": "pre", "gain_db": -9 },
                { "type": "eq", "id": "eq", "bands": [
                    { "type": "peaking", "freq": 1000, "gain_db": 2.5, "q": 1 },
                    { "type": "low_pass", "freq": 16000 } ] },
                { "type": "balance", "id": "bal", "balance": -0.5 },
                { "type": "preamp", "gain_db": -1 } ] }"#
            )
            .unwrap()
            .to_json()
        );
        // The original is not touched.
        assert_eq!(config, Config::parse(NAMED).unwrap());
    }

    #[test]
    fn a_value_that_is_not_a_number_is_not_laid() {
        let config = Config::parse(NAMED).unwrap();
        let laid = config.with_values(&[("pre.gain_db".to_string(), f32::NAN)]);
        assert_eq!(laid, config);
    }

    #[test]
    fn a_config_names_its_live_paths_without_a_controller() {
        let config = Config::parse(NAMED).unwrap();
        assert_eq!(config.live_paths(), controller(NAMED).paths());
    }

    #[test]
    fn a_config_without_ids_has_no_live_paths() {
        let config =
            Config::parse(r#"{ "version": 1, "chain": [ { "type": "preamp", "gain_db": -1 } ] }"#)
                .unwrap();
        assert!(config.live_paths().is_empty());
    }

    #[test]
    fn a_base_gives_a_graph_and_names_what_can_be_changed_live() {
        let mut controller = Controller::new(STEREO_48K);
        let compiled = controller.set_base(Config::parse(NAMED).unwrap());
        assert_eq!(compiled.graph.len(), 4);
        assert_eq!(
            controller.paths(),
            [
                "bal.balance",
                "eq.band0.freq",
                "eq.band0.gain_db",
                "eq.band0.q",
                "eq.band1.freq",
                "eq.band1.q",
                "pre.gain_db",
            ]
        );
    }

    #[test]
    fn a_live_value_becomes_one_prepared_change_once() {
        let mut controller = controller(NAMED);
        assert!(controller.set_live("pre.gain_db", -9.0));
        assert_eq!(
            changes(controller.update()),
            [Change {
                node: 0,
                change: ParamChange::preamp(-9.0)
            }]
        );
        assert!(matches!(controller.update(), Update::Nothing));
    }

    #[test]
    fn a_band_value_is_a_change_of_that_band_only() {
        let mut controller = controller(NAMED);
        assert!(controller.set_live("eq.band0.gain_db", 3.0));
        assert!(controller.set_live("eq.band1.freq", 12_000.0));
        let got = changes(controller.update());
        let bands: Vec<usize> = got
            .iter()
            .map(|c| match c.change {
                ParamChange::EqBand { band, .. } => band,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(bands, [0, 1]);
        assert!(got.iter().all(|c| c.node == 1));
    }

    #[test]
    fn a_path_that_does_not_exist_is_refused() {
        let mut controller = controller(NAMED);
        for path in [
            "nope.gain_db",
            "pre.balance",
            "eq.band1.gain_db",
            "eq.band9.q",
            "",
        ] {
            assert!(!controller.set_live(path, 1.0), "{path}");
        }
        assert!(matches!(controller.update(), Update::Nothing));
    }

    #[test]
    fn a_value_that_is_not_a_number_is_refused() {
        let mut controller = controller(NAMED);
        assert!(!controller.set_live("pre.gain_db", f32::NAN));
        assert!(!controller.set_live("pre.gain_db", f32::INFINITY));
        assert!(matches!(controller.update(), Update::Nothing));
    }

    #[test]
    fn a_value_beyond_its_range_is_limited_like_one_in_the_file() {
        let mut controller = controller(NAMED);
        controller.set_live("pre.gain_db", 100.0);
        assert_eq!(
            changes(controller.update()),
            [Change {
                node: 0,
                change: ParamChange::preamp(24.0)
            }]
        );
    }

    #[test]
    fn a_value_that_changes_which_nodes_exist_gives_a_new_graph() {
        let mut controller = controller(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "eq", "id": "eq", "bands": [
                    { "type": "peaking", "freq": 1000, "gain_db": 0 } ] } ] }"#,
        );
        controller.set_live("eq.band0.gain_db", 6.0);
        match controller.update() {
            Update::Rebuild(compiled) => assert_eq!(compiled.graph.len(), 1),
            other => panic!("expected a new graph, got {other:?}"),
        }
        // From then on the changes are measured against the new graph.
        controller.set_live("eq.band0.gain_db", 4.0);
        assert_eq!(changes(controller.update()).len(), 1);
    }

    #[test]
    fn dropping_the_live_values_returns_to_the_file() {
        let mut controller = controller(NAMED);
        controller.set_live("pre.gain_db", -9.0);
        controller.update();
        controller.drop_overlay();
        assert_eq!(
            changes(controller.update()),
            [Change {
                node: 0,
                change: ParamChange::preamp(-3.0)
            }]
        );
    }

    #[test]
    fn a_new_file_is_built_with_the_live_values_still_on_top() {
        let mut controller = controller(NAMED);
        controller.set_live("pre.gain_db", -9.0);
        controller.update();
        let compiled = controller.set_base(Config::parse(NAMED).unwrap());
        assert!(
            compiled.summary.starts_with("preamp -9.0 dB"),
            "{}",
            compiled.summary
        );
    }

    #[test]
    fn a_change_that_could_not_be_delivered_is_made_good_with_a_whole_graph() {
        let mut controller = controller(NAMED);
        controller.set_live("pre.gain_db", -9.0);
        controller.update();
        controller.resync();
        assert!(matches!(controller.update(), Update::Rebuild(_)));
        assert!(matches!(controller.update(), Update::Nothing));
    }

    #[test]
    fn without_a_base_nothing_can_be_changed() {
        let mut controller = Controller::new(STEREO_48K);
        assert!(controller.paths().is_empty());
        assert!(!controller.set_live("pre.gain_db", 1.0));
        assert!(matches!(controller.update(), Update::Nothing));
    }
}
