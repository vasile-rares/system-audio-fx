//! The chain being edited: the config the tray sent, the edits the interface makes to it and
//! what each edit needs from the tray (D-75).
//!
//! Pure data and logic, no GPUI and no pipe, so everything here is tested without a window.
//! A value that can be moved live (the node has an `id`) comes back as [`Edit::Live`], to be
//! sent with `set` so that it glides; anything else changes the structure and the whole chain
//! goes back with `config_set`.

use serde_json::{Value, json};
use sfx_engine::{Band, Config, ConfigError, EffectType, Node};
use sfx_ipc::protocol::ConfigGetResult;
use thiserror::Error;

use crate::catalog::Catalog;

#[derive(Debug, Error, PartialEq)]
pub enum ChainError {
    #[error("the tray sent a config that does not parse: {0}")]
    BadConfig(String),
    #[error("there is no effect number {0}")]
    NoNode(usize),
    #[error("effect number {node} has no band number {band}")]
    NoBand { node: usize, band: usize },
    #[error("that value does not exist on this kind of effect or band")]
    NoSuchValue,
    #[error("the catalogue does not know {0:?}")]
    UnknownKind(String),
}

/// A value of an EQ band.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Freq,
    Gain,
    Q,
}

impl Field {
    /// The name in the config file and in live paths.
    pub fn key(self) -> &'static str {
        match self {
            Self::Freq => "freq",
            Self::Gain => "gain_db",
            Self::Q => "q",
        }
    }
}

/// What the tray must be told about one change.
#[derive(Debug, Clone, PartialEq)]
pub enum Edit {
    /// A value that moves live: send `set` with this path. The tray does not change the file.
    Live { path: String, value: f32 },
    /// The structure changed (or the node has no `id` to move live): send the whole chain.
    Structure,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chain {
    config: Config,
    revision: String,
    own_config: bool,
}

impl Chain {
    pub fn from_result(got: &ConfigGetResult) -> Result<Self, ChainError> {
        let config = Config::parse(&got.config.to_string())
            .map_err(|e: ConfigError| ChainError::BadConfig(e.to_string()))?;
        Ok(Self {
            config,
            revision: got.revision.clone(),
            own_config: got.own_config,
        })
    }

    /// What the window starts from when the endpoint has no config yet: no effects, and a
    /// revision that `config_set` takes only while there still is no file.
    pub fn empty() -> Self {
        Self {
            config: Config {
                version: sfx_engine::CONFIG_VERSION,
                headroom: sfx_engine::Headroom::Auto,
                chain: Vec::new(),
            },
            revision: sfx_ipc::protocol::REVISION_NONE.to_string(),
            own_config: false,
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn nodes(&self) -> &[Node] {
        &self.config.chain
    }

    /// Trades the chain being edited for `other` (A/B, D-84). The revision stays: it is the
    /// file's, not the variant's, and the next push starts from it.
    pub fn swap_config(&mut self, other: &mut Config) {
        std::mem::swap(&mut self.config, other);
    }

    /// The revision the next `config_set` must start from.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The endpoint has a config file of its own (it does not follow `config.json`).
    pub fn own_config(&self) -> bool {
        self.own_config
    }

    /// The tray accepted the chain: it is now at `revision`.
    pub fn accepted(&mut self, revision: &str) {
        self.revision = revision.to_string();
        self.own_config = true;
    }

    /// The config as the tray takes it in `config_set`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(&self.config).unwrap_or(Value::Null)
    }

    // --- the list of effects ---

    /// Adds a new effect of `kind` at `at` (the end when it is past it), with an `id` of its
    /// own so that its values can move live. Returns where it went.
    pub fn add_effect(&mut self, kind: &EffectType, at: usize) -> Result<usize, ChainError> {
        let mut node: Node = serde_json::from_value(kind.default_node.clone())
            .map_err(|_| ChainError::UnknownKind(kind.kind.clone()))?;
        set_id(&mut node, Some(self.free_id(&kind.kind)));
        let at = at.min(self.config.chain.len());
        self.config.chain.insert(at, node);
        Ok(at)
    }

    pub fn remove_node(&mut self, index: usize) -> Result<(), ChainError> {
        self.node(index)?;
        self.config.chain.remove(index);
        Ok(())
    }

    /// Moves an effect so that it ends up at `to` (counted after it was taken out).
    pub fn move_node(&mut self, from: usize, to: usize) -> Result<usize, ChainError> {
        self.node(from)?;
        let node = self.config.chain.remove(from);
        let to = to.min(self.config.chain.len());
        self.config.chain.insert(to, node);
        Ok(to)
    }

    pub fn set_bypass(&mut self, index: usize, bypass: bool) -> Result<(), ChainError> {
        self.node_mut(index)?.set_bypassed(bypass);
        Ok(())
    }

    // --- the values of preamp and balance ---

    /// Sets the one value of a preamp (its gain) or a balance, limited to its range.
    pub fn set_node_value(
        &mut self,
        index: usize,
        value: f32,
        catalog: &Catalog,
    ) -> Result<Edit, ChainError> {
        let node = self.node_mut(index)?;
        let (kind, key) = match node {
            Node::Preamp { .. } => ("preamp", "gain_db"),
            Node::Balance { .. } => ("balance", "balance"),
            Node::Eq { .. } => return Err(ChainError::NoSuchValue),
        };
        let spec = catalog
            .node_param(kind, key)
            .ok_or_else(|| ChainError::UnknownKind(kind.to_string()))?;
        let value = limit(value, spec.min, spec.max, spec.default);
        match node {
            Node::Preamp { gain_db, .. } => *gain_db = value,
            Node::Balance { balance, .. } => *balance = value,
            Node::Eq { .. } => {}
        }
        Ok(self.edit_of(index, key, value))
    }

    // --- the bands of an EQ ---

    /// Adds a band of `band_kind` to the EQ at `index`, with the catalogue's starting values.
    pub fn add_band(
        &mut self,
        index: usize,
        band_kind: &str,
        catalog: &Catalog,
    ) -> Result<usize, ChainError> {
        let band = new_band(band_kind, catalog)?;
        let bands = self.bands_mut(index)?;
        bands.push(band);
        Ok(bands.len() - 1)
    }

    pub fn remove_band(&mut self, index: usize, band: usize) -> Result<(), ChainError> {
        let bands = self.bands_mut(index)?;
        if band >= bands.len() {
            return Err(ChainError::NoBand { node: index, band });
        }
        bands.remove(band);
        Ok(())
    }

    /// Turns a band into another kind, keeping the values both kinds have.
    pub fn change_band_kind(
        &mut self,
        index: usize,
        band: usize,
        band_kind: &str,
        catalog: &Catalog,
    ) -> Result<(), ChainError> {
        let mut new = new_band(band_kind, catalog)?;
        let old = self.band_mut(index, band)?;
        for field in [Field::Freq, Field::Gain, Field::Q] {
            if let (Some(value), true) = (get(old, field), has(&new, field)) {
                put(&mut new, field, value);
            }
        }
        *old = new;
        Ok(())
    }

    /// Sets one value of a band, limited to its range.
    pub fn set_band_value(
        &mut self,
        index: usize,
        band: usize,
        field: Field,
        value: f32,
        catalog: &Catalog,
    ) -> Result<Edit, ChainError> {
        let target = self.band_mut(index, band)?;
        if !has(target, field) {
            return Err(ChainError::NoSuchValue);
        }
        let spec = catalog
            .band_param(band_kind(target), field.key())
            .ok_or(ChainError::NoSuchValue)?;
        let value = limit(value, spec.min, spec.max, spec.default);
        put(target, field, value);
        Ok(self.edit_of(index, &format!("band{band}.{}", field.key()), value))
    }

    /// Moves a band's handle to `freq_hz` and `gain_db`. A band without gain only moves in
    /// frequency.
    pub fn drag_band(
        &mut self,
        index: usize,
        band: usize,
        freq_hz: f32,
        gain_db: f32,
        catalog: &Catalog,
    ) -> Result<Vec<Edit>, ChainError> {
        let mut edits = vec![self.set_band_value(index, band, Field::Freq, freq_hz, catalog)?];
        if has(self.band_mut(index, band)?, Field::Gain) {
            edits.push(self.set_band_value(index, band, Field::Gain, gain_db, catalog)?);
        }
        Ok(edits)
    }

    /// Multiplies a band's Q (the scroll wheel).
    pub fn scale_q(
        &mut self,
        index: usize,
        band: usize,
        factor: f32,
        catalog: &Catalog,
    ) -> Result<Edit, ChainError> {
        let q = get(self.band_mut(index, band)?, Field::Q).ok_or(ChainError::NoSuchValue)?;
        self.set_band_value(index, band, Field::Q, q * factor, catalog)
    }

    // --- helpers ---

    fn node(&self, index: usize) -> Result<&Node, ChainError> {
        self.config
            .chain
            .get(index)
            .ok_or(ChainError::NoNode(index))
    }

    fn node_mut(&mut self, index: usize) -> Result<&mut Node, ChainError> {
        self.config
            .chain
            .get_mut(index)
            .ok_or(ChainError::NoNode(index))
    }

    fn bands_mut(&mut self, index: usize) -> Result<&mut Vec<Band>, ChainError> {
        match self.node_mut(index)? {
            Node::Eq { bands, .. } => Ok(bands),
            _ => Err(ChainError::NoSuchValue),
        }
    }

    fn band_mut(&mut self, index: usize, band: usize) -> Result<&mut Band, ChainError> {
        self.bands_mut(index)?
            .get_mut(band)
            .ok_or(ChainError::NoBand { node: index, band })
    }

    /// `Live` when the node has an id, `Structure` when it has not.
    fn edit_of(&self, index: usize, tail: &str, value: f32) -> Edit {
        match self.config.chain.get(index).and_then(Node::id) {
            Some(id) => Edit::Live {
                path: format!("{id}.{tail}"),
                value,
            },
            None => Edit::Structure,
        }
    }

    /// Gives an `id` to every effect that has none, so its values can move live (D-82). Returns
    /// whether it changed anything; then the whole chain must go to the tray once.
    pub fn assign_missing_ids(&mut self) -> bool {
        let mut changed = false;
        for index in 0..self.config.chain.len() {
            if self.config.chain[index].id().is_some() {
                continue;
            }
            let id = self.free_id(node_kind(&self.config.chain[index]));
            set_id(&mut self.config.chain[index], Some(id));
            changed = true;
        }
        changed
    }

    fn free_id(&self, kind: &str) -> String {
        (1..)
            .map(|n| format!("{kind}-{n}"))
            .find(|id| {
                !self
                    .config
                    .chain
                    .iter()
                    .any(|n| n.id() == Some(id.as_str()))
            })
            .unwrap_or_else(|| kind.to_string())
    }
}

/// The name of a node's kind, as in the config file.
pub fn node_kind(node: &Node) -> &'static str {
    match node {
        Node::Preamp { .. } => "preamp",
        Node::Eq { .. } => "eq",
        Node::Balance { .. } => "balance",
    }
}

/// The name of a band's kind, as in the config file.
pub fn band_kind(band: &Band) -> &'static str {
    match band {
        Band::Peaking { .. } => "peaking",
        Band::LowShelf { .. } => "low_shelf",
        Band::HighShelf { .. } => "high_shelf",
        Band::LowPass { .. } => "low_pass",
        Band::HighPass { .. } => "high_pass",
    }
}

/// A value of a band, when this kind of band has it.
pub fn get(band: &Band, field: Field) -> Option<f32> {
    match (band, field) {
        (
            Band::Peaking { freq, .. }
            | Band::LowShelf { freq, .. }
            | Band::HighShelf { freq, .. }
            | Band::LowPass { freq, .. }
            | Band::HighPass { freq, .. },
            Field::Freq,
        ) => Some(*freq),
        (
            Band::Peaking { gain_db, .. }
            | Band::LowShelf { gain_db, .. }
            | Band::HighShelf { gain_db, .. },
            Field::Gain,
        ) => Some(*gain_db),
        (
            Band::Peaking { q, .. } | Band::LowPass { q, .. } | Band::HighPass { q, .. },
            Field::Q,
        ) => Some(*q),
        _ => None,
    }
}

fn has(band: &Band, field: Field) -> bool {
    get(band, field).is_some()
}

fn put(band: &mut Band, field: Field, value: f32) {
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

fn limit(value: f32, min: f32, max: f32, default: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

fn set_id(node: &mut Node, new: Option<String>) {
    match node {
        Node::Preamp { id, .. } | Node::Eq { id, .. } | Node::Balance { id, .. } => *id = new,
    }
}

/// A band of `band_kind` with the catalogue's starting values.
fn new_band(band_kind: &str, catalog: &Catalog) -> Result<Band, ChainError> {
    let kind = catalog
        .band_type(band_kind)
        .ok_or_else(|| ChainError::UnknownKind(band_kind.to_string()))?;
    let mut fields = serde_json::Map::new();
    fields.insert("type".into(), json!(kind.kind));
    for param in &kind.params {
        fields.insert(param.key.clone(), json!(param.default));
    }
    serde_json::from_value(Value::Object(fields))
        .map_err(|_| ChainError::UnknownKind(band_kind.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = r#"{ "version": 1, "chain": [
        { "type": "preamp", "id": "pre", "gain_db": -3 },
        { "type": "eq", "id": "eq", "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 3, "q": 1.5 },
            { "type": "low_shelf", "freq": 100, "gain_db": 2 },
            { "type": "high_pass", "freq": 40 } ] },
        { "type": "balance", "balance": 0.25 }
    ] }"#;

    fn chain() -> (Chain, Catalog) {
        let got = ConfigGetResult {
            revision: "r1".into(),
            own_config: false,
            config: serde_json::from_str(START).unwrap(),
            live_values: 0,
        };
        (Chain::from_result(&got).unwrap(), Catalog::builtin())
    }

    fn live(path: &str, value: f32) -> Edit {
        Edit::Live {
            path: path.into(),
            value,
        }
    }

    /// Whatever the edits did, the tray must be able to read the result.
    fn assert_valid(chain: &Chain) {
        let text = chain.to_value().to_string();
        assert_eq!(Config::parse(&text).unwrap(), *chain.config());
    }

    #[test]
    fn reads_what_the_tray_sent_and_gives_it_back_unchanged() {
        let (chain, _) = chain();
        assert_eq!(chain.nodes().len(), 3);
        assert_eq!(chain.revision(), "r1");
        assert!(!chain.own_config());
        assert_valid(&chain);

        let bad = ConfigGetResult {
            revision: "r".into(),
            own_config: false,
            config: json!({"version": 1, "chain": [{"type": "reverb"}]}),
            live_values: 0,
        };
        assert!(matches!(
            Chain::from_result(&bad),
            Err(ChainError::BadConfig(_))
        ));
    }

    #[test]
    fn a_new_effect_gets_an_id_nobody_else_has() {
        let (mut chain, catalog) = chain();
        let preamp = catalog.effect("preamp").unwrap();
        let first = chain.add_effect(preamp, 99).unwrap();
        let second = chain.add_effect(preamp, 0).unwrap();
        assert_eq!((first, second), (3, 0));
        // The second went in front, so the first moved one place on.
        assert_eq!(chain.nodes()[4].id(), Some("preamp-1"));
        assert_eq!(chain.nodes()[0].id(), Some("preamp-2"));
        assert_valid(&chain);
    }

    #[test]
    fn effects_without_an_id_get_one_and_the_others_keep_theirs() {
        let (mut chain, catalog) = chain();
        // The balance of the fixture has no id, so an edit of it needs the whole chain.
        assert_eq!(
            chain.set_node_value(2, -0.5, &catalog).unwrap(),
            Edit::Structure
        );
        assert!(chain.assign_missing_ids());
        let ids: Vec<_> = chain.nodes().iter().map(Node::id).collect();
        assert_eq!(ids, [Some("pre"), Some("eq"), Some("balance-1")]);
        // Now the same edit moves live, and a second call has nothing to do.
        assert_eq!(
            chain.set_node_value(2, -0.25, &catalog).unwrap(),
            live("balance-1.balance", -0.25)
        );
        assert!(!chain.assign_missing_ids());
        assert_valid(&chain);
    }

    #[test]
    fn effects_can_be_removed_moved_and_switched_off() {
        let (mut chain, _) = chain();
        assert_eq!(chain.move_node(0, 2).unwrap(), 2);
        let kinds: Vec<_> = chain.nodes().iter().map(node_kind).collect();
        assert_eq!(kinds, ["eq", "balance", "preamp"]);

        chain.set_bypass(1, true).unwrap();
        assert!(chain.nodes()[1].bypassed());
        chain.remove_node(0).unwrap();
        assert_eq!(chain.nodes().len(), 2);
        assert_eq!(chain.remove_node(5), Err(ChainError::NoNode(5)));
        assert_eq!(chain.set_bypass(5, true), Err(ChainError::NoNode(5)));
        assert_valid(&chain);
    }

    #[test]
    fn a_preamp_value_moves_live_and_is_limited_to_its_range() {
        let (mut chain, catalog) = chain();
        assert_eq!(
            chain.set_node_value(0, -6.0, &catalog),
            Ok(live("pre.gain_db", -6.0))
        );
        let max = catalog.node_param("preamp", "gain_db").unwrap().max;
        assert_eq!(
            chain.set_node_value(0, 999.0, &catalog),
            Ok(live("pre.gain_db", max))
        );
        assert!(matches!(chain.nodes()[0], Node::Preamp { gain_db, .. } if gain_db == max));
        assert_eq!(
            chain.set_node_value(1, 1.0, &catalog),
            Err(ChainError::NoSuchValue),
            "an EQ has no single value"
        );
    }

    #[test]
    fn a_node_without_an_id_cannot_move_live_so_the_whole_chain_goes() {
        let (mut chain, catalog) = chain();
        assert_eq!(
            chain.set_node_value(2, 0.5, &catalog),
            Ok(Edit::Structure),
            "the balance has no id"
        );
        assert!(matches!(chain.nodes()[2], Node::Balance { balance, .. } if balance == 0.5));
    }

    #[test]
    fn dragging_a_band_moves_frequency_and_gain_live() {
        let (mut chain, catalog) = chain();
        let edits = chain.drag_band(1, 0, 2_000.0, -4.0, &catalog).unwrap();
        assert_eq!(
            edits,
            [
                live("eq.band0.freq", 2_000.0),
                live("eq.band0.gain_db", -4.0)
            ]
        );
        // A high-pass has no gain: only the frequency moves.
        let edits = chain.drag_band(1, 2, 60.0, 9.0, &catalog).unwrap();
        assert_eq!(edits, [live("eq.band2.freq", 60.0)]);
        assert_valid(&chain);
    }

    #[test]
    fn values_are_limited_and_not_a_number_falls_back_to_the_default() {
        let (mut chain, catalog) = chain();
        let freq = catalog.band_param("peaking", "freq").unwrap();
        let edits = chain.drag_band(1, 0, 1.0e9, f32::NAN, &catalog).unwrap();
        assert_eq!(edits[0], live("eq.band0.freq", freq.max));
        assert_eq!(edits[1], live("eq.band0.gain_db", 0.0));
    }

    #[test]
    fn the_scroll_wheel_scales_q_and_stays_in_range() {
        let (mut chain, catalog) = chain();
        assert_eq!(
            chain.scale_q(1, 0, 2.0, &catalog),
            Ok(live("eq.band0.q", 3.0))
        );
        let max = catalog.band_param("peaking", "q").unwrap().max;
        assert_eq!(
            chain.scale_q(1, 0, 1000.0, &catalog),
            Ok(live("eq.band0.q", max))
        );
        assert_eq!(
            chain.scale_q(1, 1, 2.0, &catalog),
            Err(ChainError::NoSuchValue),
            "a shelf has no Q"
        );
    }

    #[test]
    fn bands_are_added_removed_and_change_kind_keeping_what_they_share() {
        let (mut chain, catalog) = chain();
        let at = chain.add_band(1, "high_shelf", &catalog).unwrap();
        assert_eq!(at, 3);
        chain.remove_band(1, 2).unwrap();
        assert_eq!(
            chain.remove_band(1, 9),
            Err(ChainError::NoBand { node: 1, band: 9 })
        );

        // The peak (1000 Hz, +3 dB, Q 1.5) becomes a shelf: no Q, same frequency and gain.
        chain.change_band_kind(1, 0, "low_shelf", &catalog).unwrap();
        let Node::Eq { bands, .. } = &chain.nodes()[1] else {
            panic!("not an EQ");
        };
        assert!(matches!(
            bands[0],
            Band::LowShelf { freq, gain_db } if freq == 1000.0 && gain_db == 3.0
        ));
        assert_eq!(
            chain.add_band(0, "peaking", &catalog),
            Err(ChainError::NoSuchValue),
            "a preamp has no bands"
        );
        assert_eq!(
            chain.add_band(1, "bell", &catalog),
            Err(ChainError::UnknownKind("bell".into()))
        );
        assert_valid(&chain);
    }

    #[test]
    fn an_empty_chain_can_be_started_and_pushed_before_any_file_exists() {
        let mut chain = Chain::empty();
        assert_eq!(chain.revision(), sfx_ipc::protocol::REVISION_NONE);
        let catalog = Catalog::builtin();
        chain
            .add_effect(catalog.effect("preamp").unwrap(), 0)
            .unwrap();
        assert_valid(&chain);
    }

    #[test]
    fn once_accepted_the_chain_is_at_the_new_revision_with_a_file_of_its_own() {
        let (mut chain, _) = chain();
        chain.accepted("r2");
        assert_eq!(chain.revision(), "r2");
        assert!(chain.own_config());
    }
}
