use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::EqBand;

/// The only config format version this build reads.
pub const CONFIG_VERSION: u32 = 1;

/// What this build of the engine understands inside a version-1 file. The engine publishes it in
/// the shared memory, so a window can tell that the installed DLL is older than itself. 1 was the
/// first format; 2 added `bypass` on a node (D-78, D-81). Raise it with every new field.
pub const CONFIG_FORMAT: u32 = 2;

/// The engine's configuration, as written in the config file (JSON).
///
/// ```json
/// { "version": 1,
///   "headroom": "auto",
///   "chain": [
///     { "type": "preamp", "gain_db": 2 },
///     { "type": "eq", "bands": [
///         { "type": "low_shelf", "freq": 100, "gain_db": 3 },
///         { "type": "peaking", "freq": 1000, "gain_db": -4, "q": 2 } ] },
///     { "type": "balance", "balance": 0.2 }
///   ] }
/// ```
///
/// Mistakes are errors, not ignored: unknown fields and types, a missing `version`, a
/// `version` this build does not know. `Config::compile` turns it into a `Graph`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub version: u32,
    /// Whether a preamp is added in front to make room for the EQ boosts. On when missing.
    #[serde(default)]
    pub headroom: Headroom,
    /// The effects, processed in this order.
    pub chain: Vec<Node>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Headroom {
    /// Lower the volume in front of the chain by the EQs' largest combined boost.
    #[default]
    Auto,
    Off,
}

/// One effect in the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Node {
    Preamp {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        bypass: bool,
        gain_db: f32,
    },
    Eq {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        bypass: bool,
        bands: Vec<Band>,
    },
    Balance {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        bypass: bool,
        balance: f32,
    },
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl Node {
    /// Whether the node is switched off: the engine leaves it out and the sound passes it
    /// unchanged, while the file keeps its values for when it is switched on again (D-78).
    pub fn bypassed(&self) -> bool {
        match self {
            Self::Preamp { bypass, .. }
            | Self::Eq { bypass, .. }
            | Self::Balance { bypass, .. } => *bypass,
        }
    }

    pub fn set_bypassed(&mut self, value: bool) {
        match self {
            Self::Preamp { bypass, .. }
            | Self::Eq { bypass, .. }
            | Self::Balance { bypass, .. } => {
                *bypass = value;
            }
        }
    }

    /// The node's gain in dB at each of `freqs_hz`, for a stream at `sample_rate`, as the engine
    /// will play it (values limited to their ranges): the curve of an EQ, a flat line at the
    /// gain of a preamp. A balance has no single curve (the two sides differ), so it is flat,
    /// and so is a bypassed node. For the interface's curve (D-75); not for the audio thread.
    pub fn response_db(&self, freqs_hz: &[f32], sample_rate: u32) -> Vec<f32> {
        if self.bypassed() {
            return vec![0.0; freqs_hz.len()];
        }
        match self {
            Self::Preamp { gain_db, .. } => {
                vec![crate::Preamp::new(*gain_db).gain_db(); freqs_hz.len()]
            }
            Self::Eq { bands, .. } => {
                let bands = bands.iter().map(Band::to_eq_band).collect();
                crate::ParametricEq::new(bands).response_db(freqs_hz, sample_rate)
            }
            Self::Balance { .. } => vec![0.0; freqs_hz.len()],
        }
    }

    /// The node's name for live parameters (`<id>.gain_db`, `<id>.band0.freq`, ...), when it
    /// has one (D-47). Only letters, digits, `-` and `_`, and unique in the chain.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Preamp { id, .. } | Self::Eq { id, .. } | Self::Balance { id, .. } => {
                id.as_deref()
            }
        }
    }
}

/// One EQ band as written in the file. `q` is optional on `peaking`, `low_pass` and
/// `high_pass`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Band {
    Peaking {
        freq: f32,
        gain_db: f32,
        #[serde(default = "default_peaking_q")]
        q: f32,
    },
    LowShelf {
        freq: f32,
        gain_db: f32,
    },
    HighShelf {
        freq: f32,
        gain_db: f32,
    },
    LowPass {
        freq: f32,
        #[serde(default = "default_pass_q")]
        q: f32,
    },
    HighPass {
        freq: f32,
        #[serde(default = "default_pass_q")]
        q: f32,
    },
}

fn default_peaking_q() -> f32 {
    1.0
}

fn default_pass_q() -> f32 {
    std::f32::consts::FRAC_1_SQRT_2
}

impl Band {
    /// This band's own gain in dB at each of `freqs_hz`, as `Node::response_db` does for a
    /// whole EQ; for drawing one band's shape.
    pub fn response_db(&self, freqs_hz: &[f32], sample_rate: u32) -> Vec<f32> {
        crate::ParametricEq::new(vec![self.to_eq_band()]).response_db(freqs_hz, sample_rate)
    }

    pub(crate) fn to_eq_band(&self) -> EqBand {
        match *self {
            Self::Peaking { freq, gain_db, q } => EqBand::peaking(freq, gain_db, q),
            Self::LowShelf { freq, gain_db } => EqBand::low_shelf(freq, gain_db),
            Self::HighShelf { freq, gain_db } => EqBand::high_shelf(freq, gain_db),
            Self::LowPass { freq, q } => EqBand::low_pass(freq, q),
            Self::HighPass { freq, q } => EqBand::high_pass(freq, q),
        }
    }
}

/// Why a config text was refused.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("not a valid config: {0}")]
    Invalid(#[from] serde_json::Error),
    #[error("config version {found} is not supported (this build reads version {CONFIG_VERSION})")]
    UnsupportedVersion { found: u32 },
    #[error("node id {id:?} is not usable: {reason}")]
    InvalidId { id: String, reason: &'static str },
}

/// Only the version, read first so that a newer file is reported as "newer" and not as
/// "unknown field" (it may well have fields we do not know).
#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

impl Config {
    /// Parses the text of a config file. Does not touch the file system.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let VersionOnly { version } = serde_json::from_str(text)?;
        if version != CONFIG_VERSION {
            return Err(ConfigError::UnsupportedVersion { found: version });
        }
        let config: Self = serde_json::from_str(text)?;
        config.check_ids()?;
        Ok(config)
    }

    /// The config as the text of a file, which `parse` reads back to the same value. Only
    /// finite numbers are ever put in a config by this crate; a caller that writes the text
    /// to disk should still `parse` it first.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Ids are part of the live parameter names, so they must be plain and not repeat.
    fn check_ids(&self) -> Result<(), ConfigError> {
        let mut seen: Vec<&str> = Vec::new();
        for id in self.chain.iter().filter_map(Node::id) {
            let invalid = |reason| ConfigError::InvalidId {
                id: id.to_string(),
                reason,
            };
            if id.is_empty() {
                return Err(invalid("it is empty"));
            }
            if !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                return Err(invalid("only letters, digits, '-' and '_' are allowed"));
            }
            if seen.contains(&id) {
                return Err(invalid("another node has the same id"));
            }
            seen.push(id);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BandKind;

    #[test]
    fn a_config_written_as_json_reads_back_the_same() {
        let config = Config::parse(ALL_BANDS).unwrap();
        assert_eq!(Config::parse(&config.to_json()).unwrap(), config);
    }

    #[test]
    fn written_json_keeps_ids_and_leaves_out_missing_ones() {
        let config = Config::parse(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "id": "pre", "gain_db": -3 },
                { "type": "balance", "balance": 0.5 } ] }"#,
        )
        .unwrap();
        let json = config.to_json();
        assert!(json.contains(r#""id": "pre""#), "{json}");
        assert!(json.contains(r#""headroom": "off""#), "{json}");
        assert_eq!(json.matches(r#""id""#).count(), 1, "{json}");
        assert_eq!(Config::parse(&json).unwrap(), config);
    }

    const ALL_BANDS: &str = r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
        { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 2 },
        { "type": "low_shelf", "freq": 100, "gain_db": 3 },
        { "type": "high_shelf", "freq": 8000, "gain_db": -2.5 },
        { "type": "low_pass", "freq": 16000, "q": 0.5 },
        { "type": "high_pass", "freq": 30 }
    ] } ] }"#;

    fn bands_of(text: &str) -> Vec<Band> {
        match Config::parse(text).unwrap().chain.remove(0) {
            Node::Eq { bands, .. } => bands,
            other => panic!("not an EQ: {other:?}"),
        }
    }

    #[test]
    fn parses_every_node_and_band_type() {
        let config = Config::parse(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "gain_db": -3 },
                { "type": "eq", "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 6 } ] },
                { "type": "balance", "balance": 0.25 }
            ] }"#,
        )
        .unwrap();
        assert_eq!(config.version, 1);
        assert_eq!(config.headroom, Headroom::Off);
        assert_eq!(config.chain.len(), 3);
        assert_eq!(
            config.chain[0],
            Node::Preamp {
                id: None,
                bypass: false,
                gain_db: -3.0
            }
        );
        assert_eq!(
            config.chain[2],
            Node::Balance {
                id: None,
                bypass: false,
                balance: 0.25
            }
        );

        let bands = bands_of(ALL_BANDS);
        assert_eq!(bands.len(), 5);
        assert_eq!(
            bands[2],
            Band::HighShelf {
                freq: 8000.0,
                gain_db: -2.5
            }
        );
    }

    #[test]
    fn headroom_is_auto_when_missing() {
        let config = Config::parse(r#"{ "version": 1, "chain": [] }"#).unwrap();
        assert_eq!(config.headroom, Headroom::Auto);
        assert!(config.chain.is_empty());
    }

    #[test]
    fn q_has_a_default() {
        let bands = bands_of(
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
                { "type": "peaking", "freq": 500, "gain_db": 1 },
                { "type": "high_pass", "freq": 30 }
            ] } ] }"#,
        );
        assert_eq!(bands[0].to_eq_band().q, 1.0);
        assert!((bands[1].to_eq_band().q - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }

    #[test]
    fn maps_to_engine_bands() {
        let kinds: Vec<BandKind> = bands_of(ALL_BANDS)
            .iter()
            .map(|band| band.to_eq_band().kind)
            .collect();
        assert_eq!(
            kinds,
            [
                BandKind::Peaking,
                BandKind::LowShelf,
                BandKind::HighShelf,
                BandKind::LowPass,
                BandKind::HighPass
            ]
        );
        assert_eq!(
            bands_of(ALL_BANDS)[0].to_eq_band(),
            EqBand::peaking(1000.0, 6.0, 2.0)
        );
    }

    #[test]
    fn rejects_mistakes_instead_of_ignoring_them() {
        for bad in [
            // unknown node type, band type, and fields at every level
            r#"{ "version": 1, "chain": [ { "type": "reverb" } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [ { "type": "bell", "freq": 1000, "gain_db": 1 } ] } ] }"#,
            r#"{ "version": 1, "chain": [], "extra": 1 }"#,
            r#"{ "version": 1, "chian": [] }"#,
            r#"{ "version": 1, "chain": [ { "type": "preamp", "gain_db": 1, "q": 1 } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [ { "type": "low_shelf", "freq": 100, "gain_db": 3, "q": 1 } ] } ] }"#,
            // missing or wrongly typed values
            r#"{ "version": 1, "chain": [ { "type": "preamp" } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "balance", "balance": "left" } ] }"#,
            r#"{ "version": 1, "headroom": "maybe", "chain": [] }"#,
            r#"{ "chain": [] }"#,
            r#"{ "version": 1 }"#,
            "not json",
            "",
        ] {
            assert!(Config::parse(bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn a_node_may_have_an_id_and_the_others_have_none() {
        let config = Config::parse(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "id": "pre", "gain_db": -3 },
                { "type": "eq", "id": "eq-main", "bands": [] },
                { "type": "balance", "id": "bal_1", "balance": 0.25 },
                { "type": "preamp", "gain_db": 1 }
            ] }"#,
        )
        .unwrap();
        let ids: Vec<_> = config.chain.iter().map(Node::id).collect();
        assert_eq!(ids, [Some("pre"), Some("eq-main"), Some("bal_1"), None]);
        assert_eq!(
            config.chain[0],
            Node::Preamp {
                id: Some("pre".into()),
                bypass: false,
                gain_db: -3.0
            }
        );
    }

    #[test]
    fn a_bad_or_repeated_id_is_refused() {
        for bad in [
            r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "", "gain_db": 0 } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "a.b", "gain_db": 0 } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "a b", "gain_db": 0 } ] }"#,
            r#"{ "version": 1, "chain": [ { "type": "preamp", "id": "caf\u00e9", "gain_db": 0 } ] }"#,
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "id": "x", "gain_db": 0 },
                { "type": "balance", "id": "x", "balance": 0 } ] }"#,
        ] {
            let error = Config::parse(bad).unwrap_err();
            assert!(
                matches!(error, ConfigError::InvalidId { .. }),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn a_newer_version_is_reported_as_such() {
        let err =
            Config::parse(r#"{ "version": 2, "chain": [], "something_new": true }"#).unwrap_err();
        assert!(
            matches!(err, ConfigError::UnsupportedVersion { found: 2 }),
            "{err}"
        );
        assert!(err.to_string().contains("version 2"), "{err}");
        assert!(Config::parse(r#"{ "version": 0, "chain": [] }"#).is_err());
    }

    // --- response curves for the interface (D-75) ---

    const RATE: u32 = 48_000;
    const FREQS: [f32; 6] = [50.0, 100.0, 500.0, 1_000.0, 4_000.0, 12_000.0];

    const EQ_CHAIN: &str = r#"{ "version": 1, "headroom": "off", "chain": [
        { "type": "eq", "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 2 },
            { "type": "low_shelf", "freq": 120, "gain_db": 4 },
            { "type": "high_shelf", "freq": 9000, "gain_db": -5 },
            { "type": "high_pass", "freq": 40 } ] } ] }"#;

    /// The gain, in dB, that the real compiled graph gives a sine at `freq`.
    fn measured_db(config: &Config, freq: f32) -> f32 {
        let compiled = config.compile(crate::StreamConfig::new(RATE, 2));
        let mut graph = compiled.graph;
        let frames = RATE as usize;
        let mut samples: Vec<f32> = (0..frames)
            .flat_map(|n| {
                let x = 0.1 * (std::f32::consts::TAU * freq * n as f32 / RATE as f32).sin();
                [x, x]
            })
            .collect();
        let mut buffer = crate::AudioBuffer::new(&mut samples, 2).unwrap();
        graph.process(&mut buffer);
        let tail = |from: usize| -> f32 {
            let part = &samples[from * 2..];
            (part.iter().map(|x| x * x).sum::<f32>() / part.len() as f32).sqrt()
        };
        // The second half only: the filters have settled.
        20.0 * (tail(frames / 2) / (0.1 / 2f32.sqrt())).log10()
    }

    #[test]
    fn the_curve_is_the_gain_the_real_engine_gives() {
        let config = Config::parse(EQ_CHAIN).unwrap();
        let curve = config.chain[0].response_db(&FREQS, RATE);
        for (freq, drawn) in FREQS.iter().zip(&curve) {
            let heard = measured_db(&config, *freq);
            assert!(
                (heard - drawn).abs() < 0.05,
                "at {freq} Hz the curve says {drawn} dB, the engine gives {heard} dB"
            );
        }
        assert!(curve.iter().any(|db| db.abs() > 3.0), "{curve:?}");
    }

    #[test]
    fn values_the_engine_limits_are_drawn_limited() {
        let wild = Config::parse(
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 99, "q": 1 } ] } ] }"#,
        )
        .unwrap();
        let limited = Config::parse(
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 24, "q": 1 } ] } ] }"#,
        )
        .unwrap();
        assert_eq!(
            wild.chain[0].response_db(&FREQS, RATE),
            limited.chain[0].response_db(&FREQS, RATE)
        );
    }

    #[test]
    fn a_node_curve_is_the_sum_of_its_band_curves() {
        let config = Config::parse(EQ_CHAIN).unwrap();
        let Node::Eq { bands, .. } = &config.chain[0] else {
            panic!("not an EQ");
        };
        let whole = config.chain[0].response_db(&FREQS, RATE);
        for (i, drawn) in whole.iter().enumerate() {
            let sum: f32 = bands.iter().map(|b| b.response_db(&FREQS, RATE)[i]).sum();
            assert!((sum - drawn).abs() < 1e-4, "{sum} vs {drawn}");
        }
    }

    #[test]
    fn flat_nodes_are_flat_and_a_preamp_is_a_line_at_its_gain() {
        let config = Config::parse(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": -6 },
                { "type": "preamp", "gain_db": 99 },
                { "type": "balance", "balance": 0.5 },
                { "type": "eq", "bands": [] } ] }"#,
        )
        .unwrap();
        let curve = |i: usize| config.chain[i].response_db(&FREQS, RATE);
        assert_eq!(curve(0), vec![-6.0; FREQS.len()]);
        assert_eq!(
            curve(1),
            vec![24.0; FREQS.len()],
            "limited like the engine does"
        );
        assert_eq!(curve(2), vec![0.0; FREQS.len()]);
        assert_eq!(curve(3), vec![0.0; FREQS.len()]);
    }

    #[test]
    fn odd_frequencies_never_give_nan() {
        let config = Config::parse(EQ_CHAIN).unwrap();
        let odd = [f32::NAN, f32::INFINITY, 0.0, -5.0, 24_000.0];
        for db in config.chain[0].response_db(&odd, RATE) {
            assert!(db.is_finite(), "{db}");
        }
        assert!(config.chain[0].response_db(&[], RATE).is_empty());
    }

    // --- bypass (D-78) ---

    const BYPASSED: &str = r#"{ "version": 1, "headroom": "off", "chain": [
        { "type": "preamp", "id": "pre", "bypass": true, "gain_db": -12 },
        { "type": "eq", "bypass": true, "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 9 } ] },
        { "type": "balance", "bypass": false, "balance": 0.5 } ] }"#;

    #[test]
    fn a_node_is_not_bypassed_unless_the_file_says_so_and_the_file_stays_short() {
        let config = Config::parse(BYPASSED).unwrap();
        let flags: Vec<_> = config.chain.iter().map(Node::bypassed).collect();
        assert_eq!(flags, [true, true, false]);

        let text = config.to_json();
        assert_eq!(
            text.matches("\"bypass\"").count(),
            2,
            "false is left out: {text}"
        );
        assert_eq!(Config::parse(&text).unwrap(), config);
    }

    #[test]
    fn a_bypassed_node_keeps_its_values_and_can_be_switched_back_on() {
        let mut config = Config::parse(BYPASSED).unwrap();
        config.chain[0].set_bypassed(false);
        assert!(matches!(
            config.chain[0],
            Node::Preamp { gain_db, bypass: false, .. } if gain_db == -12.0
        ));
    }

    #[test]
    fn the_engine_leaves_bypassed_nodes_out_and_their_curve_is_flat() {
        let config = Config::parse(BYPASSED).unwrap();
        let compiled = config.compile(crate::StreamConfig::new(RATE, 2));
        assert_eq!(compiled.summary, "balance +0.50");
        assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
        assert_eq!(
            config.chain[1].response_db(&FREQS, RATE),
            vec![0.0; FREQS.len()]
        );
        // A bypassed EQ does not ask for headroom either.
        let auto =
            Config::parse(&BYPASSED.replace("\"headroom\": \"off\"", "\"headroom\": \"auto\""))
                .unwrap();
        assert_eq!(
            auto.compile(crate::StreamConfig::new(RATE, 2)).headroom_db,
            0.0
        );
    }

    #[test]
    fn a_bypassed_node_still_has_its_live_paths() {
        let config = Config::parse(BYPASSED).unwrap();
        assert!(config.live_paths().contains(&"pre.gain_db".to_string()));
    }
}
