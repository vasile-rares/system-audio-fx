//! How values are written for people and read back from what they type. Pure, so the exact
//! strings are tested.

use sfx_engine::Node;

/// `1000` -> `1000`, `1250` -> `1.25k`, `20000` -> `20k`; the unit is shown next to it.
pub fn hz(value: f32) -> String {
    if value >= 1_000.0 {
        let k = value / 1_000.0;
        let text = format!("{k:.2}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        format!("{text}k")
    } else {
        format!("{value:.0}")
    }
}

/// What a person typed as a frequency: `440`, `1.5k`, `1,5 k`, `2kHz`.
pub fn parse_hz(text: &str) -> Option<f32> {
    let text = text.trim().to_lowercase().replace(',', ".");
    let text = text.strip_suffix("hz").unwrap_or(&text).trim();
    let (number, scale) = match text.strip_suffix('k') {
        Some(rest) => (rest.trim(), 1_000.0),
        None => (text, 1.0),
    };
    let value = number.parse::<f32>().ok()? * scale;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// `+2.5`, `-3.0`, `0.0`; the unit is shown next to it. The minus is a real minus sign.
pub fn db(value: f32) -> String {
    let text = format!("{value:+.1}");
    let text = if text == "+0.0" || text == "-0.0" {
        "0.0".to_string()
    } else {
        text
    };
    text.replace('-', "\u{2212}")
}

/// What a person typed as a gain: `-3`, `+2,5`, `-3 dB`, with a plain or a real minus sign.
pub fn parse_db(text: &str) -> Option<f32> {
    let text = text
        .trim()
        .to_lowercase()
        .replace(',', ".")
        .replace('\u{2212}', "-");
    let text = text.strip_suffix("db").unwrap_or(&text).trim();
    let value = text.parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

pub fn q(value: f32) -> String {
    format!("{value:.2}")
}

pub fn parse_q(text: &str) -> Option<f32> {
    let value = text.trim().replace(',', ".").parse::<f32>().ok()?;
    (value.is_finite() && value > 0.0).then_some(value)
}

/// `Centre`, `Left 25 %`, `Right 40 %`.
pub fn balance(value: f32) -> String {
    let percent = (value.abs() * 100.0).round();
    if percent < 1.0 {
        "Centre".to_string()
    } else if value < 0.0 {
        format!("Left {percent:.0} %")
    } else {
        format!("Right {percent:.0} %")
    }
}

/// What a person typed as a balance: `-25`, `L 25`, `right 40`, `0`, `centre`. In percent, and
/// the result is -1..=1.
pub fn parse_balance(text: &str) -> Option<f32> {
    let text = text
        .trim()
        .to_lowercase()
        .replace(',', ".")
        .replace('%', "");
    let text = text.trim();
    if text.starts_with("c") {
        return Some(0.0);
    }
    let (sign, rest) = if let Some(rest) = text.strip_prefix("left") {
        (-1.0, rest)
    } else if let Some(rest) = text.strip_prefix('l') {
        (-1.0, rest)
    } else if let Some(rest) = text.strip_prefix("right") {
        (1.0, rest)
    } else if let Some(rest) = text.strip_prefix('r') {
        (1.0, rest)
    } else {
        (1.0, text)
    };
    let value = rest.trim().parse::<f32>().ok()?;
    value
        .is_finite()
        .then_some((sign * value / 100.0).clamp(-1.0, 1.0))
}

/// The line under an effect's name in the signal path.
pub fn node_summary(node: &Node) -> String {
    if node.bypassed() {
        return "Off".to_string();
    }
    match node {
        Node::Preamp { gain_db, .. } => format!("{} dB", db(*gain_db)),
        Node::Eq { bands, .. } => match bands.len() {
            0 => "No bands".to_string(),
            1 => "1 band".to_string(),
            n => format!("{n} bands"),
        },
        Node::Balance { balance: b, .. } => balance(*b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::Config;

    #[test]
    fn frequencies_read_the_way_people_write_them() {
        assert_eq!(hz(60.0), "60");
        assert_eq!(hz(999.6), "1000");
        assert_eq!(hz(1_000.0), "1k");
        assert_eq!(hz(1_250.0), "1.25k");
        assert_eq!(hz(20_000.0), "20k");
        for (typed, value) in [
            ("440", 440.0),
            (" 1.5k ", 1_500.0),
            ("1,5 k", 1_500.0),
            ("2kHz", 2_000.0),
            ("80 Hz", 80.0),
            ("1K", 1_000.0),
        ] {
            assert_eq!(parse_hz(typed), Some(value), "{typed:?}");
        }
        for typed in ["", "k", "abc", "-5", "0", "NaN", "inf"] {
            assert_eq!(parse_hz(typed), None, "{typed:?}");
        }
    }

    #[test]
    fn gains_have_a_sign_a_real_minus_and_no_negative_zero() {
        assert_eq!(db(2.5), "+2.5");
        assert_eq!(db(-3.0), "\u{2212}3.0");
        assert_eq!(db(0.0), "0.0");
        assert_eq!(db(-0.04), "0.0");
        for (typed, value) in [
            ("-3", -3.0),
            ("+2,5", 2.5),
            ("\u{2212}3 dB", -3.0),
            ("6", 6.0),
        ] {
            assert_eq!(parse_db(typed), Some(value), "{typed:?}");
        }
        assert_eq!(parse_db("loud"), None);
        assert_eq!(parse_db("inf"), None);
    }

    #[test]
    fn q_and_balance_round_trip() {
        assert_eq!(q(1.0), "1.00");
        assert_eq!(parse_q("1,5"), Some(1.5));
        assert_eq!(parse_q("0"), None);

        assert_eq!(balance(0.0), "Centre");
        assert_eq!(balance(-0.25), "Left 25 %");
        assert_eq!(balance(0.4), "Right 40 %");
        for (typed, value) in [
            ("0", 0.0),
            ("centre", 0.0),
            ("-25", -0.25),
            ("L 25", -0.25),
            ("left 25 %", -0.25),
            ("right 40", 0.4),
            ("R40", 0.4),
            ("250", 1.0),
        ] {
            assert_eq!(parse_balance(typed), Some(value), "{typed:?}");
        }
        assert_eq!(parse_balance("middle"), None);
    }

    #[test]
    fn the_signal_path_says_what_each_effect_is_doing() {
        let config = Config::parse(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": -3 },
                { "type": "eq", "bands": [ { "type": "high_pass", "freq": 40 } ] },
                { "type": "eq", "bands": [] },
                { "type": "balance", "balance": -0.25 },
                { "type": "balance", "bypass": true, "balance": 0.5 } ] }"#,
        )
        .unwrap();
        let lines: Vec<_> = config.chain.iter().map(node_summary).collect();
        assert_eq!(
            lines,
            ["\u{2212}3.0 dB", "1 band", "No bands", "Left 25 %", "Off"]
        );
    }
}
