//! The effect catalogue the tray sent (`effect_types`), with lookups for ranges and defaults.

use serde_json::Value;
use sfx_engine::{BandType, EffectType, ParamSpec};

#[derive(Debug, Clone, PartialEq)]
pub struct Catalog {
    types: Vec<EffectType>,
}

impl Catalog {
    /// From the answer of the tray's `effect_types`.
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        Ok(Self {
            types: serde_json::from_value(value)?,
        })
    }

    /// The catalogue of this build, for tests and for a UI that has not heard from the tray.
    pub fn builtin() -> Self {
        Self {
            types: sfx_engine::effect_types(),
        }
    }

    pub fn types(&self) -> &[EffectType] {
        &self.types
    }

    pub fn effect(&self, kind: &str) -> Option<&EffectType> {
        self.types.iter().find(|t| t.kind == kind)
    }

    pub fn band_type(&self, band_kind: &str) -> Option<&BandType> {
        self.effect("eq")?
            .band_types
            .iter()
            .find(|b| b.kind == band_kind)
    }

    /// A value of an effect itself (`gain_db` of a preamp, `balance`).
    pub fn node_param(&self, kind: &str, key: &str) -> Option<&ParamSpec> {
        self.effect(kind)?.params.iter().find(|p| p.key == key)
    }

    /// A value of an EQ band (`freq`, `gain_db`, `q`).
    pub fn band_param(&self, band_kind: &str, key: &str) -> Option<&ParamSpec> {
        self.band_type(band_kind)?
            .params
            .iter()
            .find(|p| p.key == key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ranges_of_node_and_band_values() {
        let catalog = Catalog::builtin();
        let gain = catalog.node_param("preamp", "gain_db").unwrap();
        assert!(gain.min < 0.0 && gain.max > 0.0);
        assert!(catalog.band_param("peaking", "q").is_some());
        assert!(
            catalog.band_param("low_shelf", "q").is_none(),
            "a shelf has no Q"
        );
        assert!(catalog.effect("reverb").is_none());
    }

    #[test]
    fn reads_what_the_tray_sends() {
        let sent = serde_json::to_value(sfx_engine::effect_types()).unwrap();
        assert_eq!(Catalog::from_value(sent).unwrap(), Catalog::builtin());
        assert!(Catalog::from_value(serde_json::json!("nope")).is_err());
    }
}
