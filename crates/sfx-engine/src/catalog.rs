//! The catalogue of effect types the interface offers (D-75): what each type is called, its
//! parameters with their ranges and defaults, and the node to put in the chain when it is added.
//!
//! Ranges and defaults are read from the effects' own `params()`, so the interface can never
//! offer a value an effect would limit.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Balance, Effect, EqBand, ParamInfo, ParametricEq, Preamp};

/// One adjustable value of an effect or of an EQ band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    /// The field name in the config file (`gain_db`, `freq`, `q`, `balance`).
    pub key: String,
    pub name: String,
    pub unit: String,
    pub min: f32,
    pub max: f32,
    pub default: f32,
}

/// One kind of EQ band.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BandType {
    /// The `type` of the band in the config file (`peaking`, `low_shelf`, ...).
    pub kind: String,
    pub name: String,
    /// The fields a band of this kind has, with the values a new one starts with.
    pub params: Vec<ParamSpec>,
}

/// One kind of effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectType {
    /// The `type` of the node in the config file (`preamp`, `eq`, `balance`).
    pub kind: String,
    pub name: String,
    /// The node's own values; empty for an EQ, which has bands instead.
    pub params: Vec<ParamSpec>,
    /// The kinds of band an EQ has; empty for the other effects.
    pub band_types: Vec<BandType>,
    /// The node a new effect of this kind starts as. Without an `id`: the interface gives one.
    pub default_node: Value,
}

fn spec(key: &str, name: &str, unit: &str, info: &ParamInfo) -> ParamSpec {
    ParamSpec {
        key: key.into(),
        name: name.into(),
        unit: unit.into(),
        min: info.min,
        max: info.max,
        default: info.default,
    }
}

/// The ranges of an EQ band's frequency, gain and Q, from a one-band `ParametricEq`.
fn eq_band_ranges() -> [ParamInfo; 3] {
    let mut params = ParametricEq::new(vec![EqBand::peaking(1_000.0, 0.0, 1.0)])
        .params()
        .into_iter();
    let mut next = || {
        params
            .next()
            .unwrap_or_else(|| ParamInfo::new("", 0.0, 0.0, 0.0))
    };
    [next(), next(), next()]
}

fn band_type(
    kind: &str,
    name: &str,
    start: EqBand,
    with_gain: bool,
    with_q: bool,
    ranges: &[ParamInfo; 3],
) -> BandType {
    let with_default = |info: &ParamInfo, default: f32| ParamInfo {
        default,
        ..info.clone()
    };
    let mut params = vec![spec(
        "freq",
        "Frequency",
        "Hz",
        &with_default(&ranges[0], start.freq_hz),
    )];
    if with_gain {
        params.push(spec(
            "gain_db",
            "Gain",
            "dB",
            &with_default(&ranges[1], start.gain_db),
        ));
    }
    if with_q {
        params.push(spec("q", "Q", "", &with_default(&ranges[2], start.q)));
    }
    BandType {
        kind: kind.into(),
        name: name.into(),
        params,
    }
}

/// Every effect type the engine can build, in the order the interface lists them.
pub fn effect_types() -> Vec<EffectType> {
    let preamp = Preamp::new(0.0).params();
    let balance = Balance::new(0.0).params();
    let ranges = eq_band_ranges();
    vec![
        EffectType {
            kind: "preamp".into(),
            name: "Preamp".into(),
            params: preamp
                .first()
                .map(|info| spec("gain_db", "Gain", "dB", info))
                .into_iter()
                .collect(),
            band_types: Vec::new(),
            default_node: json!({ "type": "preamp", "gain_db": 0.0 }),
        },
        EffectType {
            kind: "eq".into(),
            name: "Equalizer".into(),
            params: Vec::new(),
            band_types: vec![
                band_type(
                    "peaking",
                    "Peak",
                    EqBand::peaking(1_000.0, 0.0, 1.0),
                    true,
                    true,
                    &ranges,
                ),
                band_type(
                    "low_shelf",
                    "Low shelf",
                    EqBand::low_shelf(100.0, 0.0),
                    true,
                    false,
                    &ranges,
                ),
                band_type(
                    "high_shelf",
                    "High shelf",
                    EqBand::high_shelf(8_000.0, 0.0),
                    true,
                    false,
                    &ranges,
                ),
                band_type(
                    "low_pass",
                    "Low pass",
                    EqBand::low_pass(16_000.0, std::f32::consts::FRAC_1_SQRT_2),
                    false,
                    true,
                    &ranges,
                ),
                band_type(
                    "high_pass",
                    "High pass",
                    EqBand::high_pass(30.0, std::f32::consts::FRAC_1_SQRT_2),
                    false,
                    true,
                    &ranges,
                ),
            ],
            default_node: json!({ "type": "eq", "bands": [] }),
        },
        EffectType {
            kind: "balance".into(),
            name: "Balance".into(),
            params: balance
                .first()
                .map(|info| spec("balance", "Balance", "", info))
                .into_iter()
                .collect(),
            band_types: Vec::new(),
            default_node: json!({ "type": "balance", "balance": 0.0 }),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Node};

    fn kind_of<'a>(types: &'a [EffectType], kind: &str) -> &'a EffectType {
        types.iter().find(|t| t.kind == kind).unwrap()
    }

    #[test]
    fn lists_the_three_effects_in_a_fixed_order() {
        let kinds: Vec<_> = effect_types().into_iter().map(|t| t.kind).collect();
        assert_eq!(kinds, ["preamp", "eq", "balance"]);
    }

    #[test]
    fn ranges_are_the_ones_the_effects_enforce() {
        let types = effect_types();
        let preamp = &kind_of(&types, "preamp").params[0];
        let info = &Preamp::new(0.0).params()[0];
        assert_eq!((preamp.min, preamp.max), (info.min, info.max));
        let balance = &kind_of(&types, "balance").params[0];
        assert_eq!((balance.min, balance.max), (-1.0, 1.0));

        let peaking = &kind_of(&types, "eq").band_types[0];
        let keys: Vec<_> = peaking.params.iter().map(|p| p.key.as_str()).collect();
        assert_eq!(keys, ["freq", "gain_db", "q"]);
        assert_eq!(
            (peaking.params[0].min, peaking.params[0].max),
            (20.0, 20_000.0)
        );
        assert_eq!(
            (peaking.params[1].min, peaking.params[1].max),
            (-24.0, 24.0)
        );
    }

    #[test]
    fn each_band_kind_has_only_the_fields_the_config_accepts() {
        let types = effect_types();
        for band in &kind_of(&types, "eq").band_types {
            let mut fields = serde_json::Map::new();
            fields.insert("type".into(), json!(band.kind));
            for param in &band.params {
                fields.insert(param.key.clone(), json!(param.default));
            }
            let text = json!({ "version": 1, "chain": [
                { "type": "eq", "bands": [Value::Object(fields)] } ] });
            assert!(
                Config::parse(&text.to_string()).is_ok(),
                "band {} is refused: {text}",
                band.kind
            );
        }
    }

    #[test]
    fn every_default_node_is_a_valid_node_of_its_own_kind() {
        for effect in effect_types() {
            let text = json!({ "version": 1, "chain": [effect.default_node] });
            let config = Config::parse(&text.to_string()).unwrap();
            let kind = match config.chain[0] {
                Node::Preamp { .. } => "preamp",
                Node::Eq { .. } => "eq",
                Node::Balance { .. } => "balance",
            };
            assert_eq!(kind, effect.kind);
        }
    }

    #[test]
    fn the_catalogue_survives_a_trip_through_json() {
        let types = effect_types();
        let text = serde_json::to_string(&types).unwrap();
        assert_eq!(
            serde_json::from_str::<Vec<EffectType>>(&text).unwrap(),
            types
        );
    }
}
