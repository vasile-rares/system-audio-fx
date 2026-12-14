use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::EqBand;

/// The only config format version this build reads.
pub const CONFIG_VERSION: u32 = 1;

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
        gain_db: f32,
    },
    Eq {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        bands: Vec<Band>,
    },
    Balance {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        balance: f32,
    },
}

impl Node {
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
                gain_db: -3.0
            }
        );
        assert_eq!(
            config.chain[2],
            Node::Balance {
                id: None,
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
}
