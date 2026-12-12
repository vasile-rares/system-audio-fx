use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;
use sfx_engine::{EqBand, ParamInfo};

/// An EQ preset file. Temporary format for this tool; the real config format is decided in
/// milestone M3.
///
/// ```json
/// { "bands": [
///     { "type": "low_shelf", "freq": 100, "gain_db": 3 },
///     { "type": "peaking", "freq": 1000, "gain_db": -4, "q": 2 }
/// ] }
/// ```
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preset {
    pub bands: Vec<Band>,
}

/// One band as written in the file. `q` is optional on `peaking`, `low_pass` and `high_pass`.
#[derive(Debug, Deserialize, PartialEq)]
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

impl Preset {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read the preset {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid preset {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        Ok(serde_json::from_str(text)?)
    }

    pub fn eq_bands(&self) -> Vec<EqBand> {
        self.bands.iter().map(Band::to_eq_band).collect()
    }
}

impl Band {
    fn to_eq_band(&self) -> EqBand {
        match *self {
            Self::Peaking { freq, gain_db, q } => EqBand::peaking(freq, gain_db, q),
            Self::LowShelf { freq, gain_db } => EqBand::low_shelf(freq, gain_db),
            Self::HighShelf { freq, gain_db } => EqBand::high_shelf(freq, gain_db),
            Self::LowPass { freq, q } => EqBand::low_pass(freq, q),
            Self::HighPass { freq, q } => EqBand::high_pass(freq, q),
        }
    }
}

/// Compares the bands as written with the ones the EQ accepted (`params` lists the accepted
/// starting values) and describes every value that had to be limited to its range.
pub fn limit_warnings(requested: &[EqBand], accepted: &[ParamInfo]) -> Vec<String> {
    let mut warnings = Vec::new();
    for (band, params) in requested.iter().zip(accepted.chunks(3)) {
        for (asked, param) in [band.freq_hz, band.gain_db, band.q].into_iter().zip(params) {
            if (asked - param.default).abs() > 1e-6 {
                warnings.push(format!(
                    "{}: {asked} is outside {}..{}, using {}",
                    param.name, param.min, param.max, param.default
                ));
            }
        }
    }
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{BandKind, Effect, ParametricEq};

    const ALL_TYPES: &str = r#"{ "bands": [
        { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 2 },
        { "type": "low_shelf", "freq": 100, "gain_db": 3 },
        { "type": "high_shelf", "freq": 8000, "gain_db": -2.5 },
        { "type": "low_pass", "freq": 16000, "q": 0.5 },
        { "type": "high_pass", "freq": 30 }
    ] }"#;

    #[test]
    fn parses_every_band_type() {
        let preset = Preset::parse(ALL_TYPES).unwrap();
        assert_eq!(preset.bands.len(), 5);
        assert_eq!(
            preset.bands[0],
            Band::Peaking {
                freq: 1000.0,
                gain_db: 6.0,
                q: 2.0
            }
        );
        assert_eq!(
            preset.bands[2],
            Band::HighShelf {
                freq: 8000.0,
                gain_db: -2.5
            }
        );
    }

    #[test]
    fn q_has_a_default() {
        let preset = Preset::parse(
            r#"{ "bands": [
                { "type": "peaking", "freq": 500, "gain_db": 1 },
                { "type": "high_pass", "freq": 30 }
            ] }"#,
        )
        .unwrap();
        let bands = preset.eq_bands();
        assert_eq!(bands[0].q, 1.0);
        assert!((bands[1].q - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
    }

    #[test]
    fn maps_to_engine_bands() {
        let bands = Preset::parse(ALL_TYPES).unwrap().eq_bands();
        let kinds: Vec<BandKind> = bands.iter().map(|b| b.kind).collect();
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
        assert_eq!(bands[0], EqBand::peaking(1000.0, 6.0, 2.0));
    }

    #[test]
    fn an_empty_preset_is_valid() {
        assert!(
            Preset::parse(r#"{ "bands": [] }"#)
                .unwrap()
                .bands
                .is_empty()
        );
    }

    #[test]
    fn rejects_mistakes_instead_of_ignoring_them() {
        for bad in [
            r#"{ "bands": [ { "type": "bell", "freq": 1000, "gain_db": 1 } ] }"#,
            r#"{ "bands": [ { "type": "peaking", "freq": 1000 } ] }"#,
            r#"{ "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 1, "gain": 3 } ] }"#,
            r#"{ "bands": [ { "type": "low_shelf", "freq": 100, "gain_db": 3, "q": 1 } ] }"#,
            r#"{ "bnads": [] }"#,
            r#"{ "bands": [ { "type": "peaking", "freq": "1k", "gain_db": 1 } ] }"#,
            "not json",
            "",
        ] {
            assert!(Preset::parse(bad).is_err(), "accepted: {bad}");
        }
    }

    #[test]
    fn reports_values_that_were_limited() {
        let bands = Preset::parse(
            r#"{ "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 6 },
                { "type": "peaking", "freq": 10, "gain_db": 40, "q": 1 }
            ] }"#,
        )
        .unwrap()
        .eq_bands();
        let eq = ParametricEq::new(bands.clone());

        let warnings = limit_warnings(&bands, &eq.params());
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].starts_with("Band 2 frequency"), "{warnings:?}");
        assert!(warnings[1].starts_with("Band 2 gain"), "{warnings:?}");
    }

    #[test]
    fn no_warnings_when_everything_is_in_range() {
        let bands = Preset::parse(ALL_TYPES).unwrap().eq_bands();
        let eq = ParametricEq::new(bands.clone());
        assert!(limit_warnings(&bands, &eq.params()).is_empty());
    }
}
