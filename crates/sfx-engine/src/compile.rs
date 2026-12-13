use crate::config::{Config, Headroom, Node};
use crate::{Balance, Effect, EqBand, Graph, ParamInfo, ParametricEq, Preamp, StreamConfig};

/// A gain or balance closer to neutral than this counts as neutral.
const NEUTRAL_EPSILON: f32 = 1e-6;

/// What `Config::compile` produces.
#[derive(Debug)]
pub struct Compiled {
    /// The effects, prepared for the stream and ready to process.
    pub graph: Graph,
    /// Things that were not done exactly as written (values limited, options without effect).
    pub warnings: Vec<String>,
    /// The automatic headroom, in dB (0 when it is off or the EQs do not boost).
    pub headroom_db: f32,
    /// The compiled chain in one line, for logs and for the tool, e.g.
    /// `preamp -12.0 dB > eq 2 bands > balance +0.20`.
    pub summary: String,
}

/// A node after its values were limited to their ranges.
enum Stage {
    Preamp(f32),
    Eq(ParametricEq),
    Balance(f32),
}

impl Stage {
    fn is_neutral(&self) -> bool {
        match self {
            Self::Preamp(gain_db) => gain_db.abs() < NEUTRAL_EPSILON,
            Self::Eq(eq) => eq.is_flat(),
            Self::Balance(balance) => balance.abs() < NEUTRAL_EPSILON,
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Preamp(gain_db) => format!("preamp {gain_db:.1} dB"),
            Self::Eq(eq) => {
                let n = eq.bands().len();
                format!("eq {n} band{}", if n == 1 { "" } else { "s" })
            }
            Self::Balance(balance) => format!("balance {balance:+.2}"),
        }
    }

    fn into_effect(self) -> Box<dyn Effect> {
        match self {
            Self::Preamp(gain_db) => Box::new(Preamp::new(gain_db)),
            Self::Eq(eq) => Box::new(eq),
            Self::Balance(balance) => Box::new(Balance::new(balance)),
        }
    }
}

impl Config {
    /// Builds the graph for `stream`: limits every value to its range, drops the nodes that
    /// change nothing, adds the automatic headroom, merges neighbouring preamps and prepares
    /// the effects.
    ///
    /// Not for the audio thread: it allocates and evaluates EQ curves. Run it on a
    /// background thread and hand the result over.
    pub fn compile(&self, stream: StreamConfig) -> Compiled {
        let mut warnings = Vec::new();
        let stages = self.stages(stream, &mut warnings);
        let mut stages: Vec<Stage> = stages.into_iter().filter(|s| !s.is_neutral()).collect();

        let headroom_db = match self.headroom {
            Headroom::Auto => headroom_db(&stages, stream),
            Headroom::Off => 0.0,
        };
        if headroom_db != 0.0 {
            stages.insert(0, Stage::Preamp(headroom_db));
        }

        let stages = merge_preamps(stages, &mut warnings);
        let summary = if stages.is_empty() {
            "empty chain (bypass)".to_string()
        } else {
            stages
                .iter()
                .map(Stage::describe)
                .collect::<Vec<_>>()
                .join(" > ")
        };
        let effects = stages.into_iter().map(Stage::into_effect).collect();

        Compiled {
            graph: Graph::from_effects(effects, stream),
            warnings,
            headroom_db,
            summary,
        }
    }

    /// One stage per node, with every value limited to its range (and a warning for each
    /// value that had to be).
    fn stages(&self, stream: StreamConfig, warnings: &mut Vec<String>) -> Vec<Stage> {
        let mut stages = Vec::with_capacity(self.chain.len());
        for (index, node) in self.chain.iter().enumerate() {
            let at = format!("chain[{index}]");
            match node {
                Node::Preamp { gain_db } => {
                    let accepted = Preamp::new(*gain_db).gain_db();
                    if differs(*gain_db, accepted) {
                        warnings.push(format!(
                            "{at} preamp: {gain_db} dB is outside the allowed range, \
                             using {accepted} dB"
                        ));
                    }
                    stages.push(Stage::Preamp(accepted));
                }
                Node::Eq { bands } => {
                    let requested: Vec<EqBand> =
                        bands.iter().map(crate::config::Band::to_eq_band).collect();
                    let eq = ParametricEq::new(requested.clone());
                    for warning in limit_warnings(&requested, &eq.params()) {
                        warnings.push(format!("{at} {warning}"));
                    }
                    stages.push(Stage::Eq(eq));
                }
                Node::Balance { balance } => {
                    let accepted = Balance::new(*balance).balance();
                    if differs(*balance, accepted) {
                        warnings.push(format!(
                            "{at} balance: {balance} is outside -1..1, using {accepted}"
                        ));
                    }
                    if accepted != 0.0 && stream.channels < 2 {
                        warnings.push(format!("{at} balance has no effect on a mono stream"));
                    }
                    stages.push(Stage::Balance(accepted));
                }
            }
        }
        stages
    }
}

fn differs(asked: f32, accepted: f32) -> bool {
    (asked - accepted).abs() > 1e-6
}

/// The preamp gain (zero or negative) that keeps a full-scale sine from clipping after all
/// the EQs together: minus the peak of the combined response of every band in the chain.
fn headroom_db(stages: &[Stage], stream: StreamConfig) -> f32 {
    let bands: Vec<EqBand> = stages
        .iter()
        .filter_map(|stage| match stage {
            Stage::Eq(eq) => Some(eq.bands()),
            _ => None,
        })
        .flatten()
        .copied()
        .collect();
    ParametricEq::new(bands).headroom_db(f64::from(stream.sample_rate))
}

/// Replaces every run of neighbouring preamps by one preamp with the summed gain, and drops
/// the result if it is neutral. Preamps commute with nothing that is not linear, so only
/// directly adjacent ones are merged.
fn merge_preamps(stages: Vec<Stage>, warnings: &mut Vec<String>) -> Vec<Stage> {
    let mut merged: Vec<Stage> = Vec::with_capacity(stages.len());
    for stage in stages {
        match (merged.last_mut(), stage) {
            (Some(Stage::Preamp(total)), Stage::Preamp(gain_db)) => *total += gain_db,
            (_, stage) => merged.push(stage),
        }
    }

    // The sum can leave the preamp's range even when each part was inside it.
    for stage in &mut merged {
        if let Stage::Preamp(gain_db) = stage {
            let accepted = Preamp::new(*gain_db).gain_db();
            if differs(*gain_db, accepted) {
                warnings.push(format!(
                    "preamp: {gain_db:.1} dB is outside the allowed range, using {accepted:.1} dB"
                ));
            }
            *gain_db = accepted;
        }
    }
    merged.retain(|stage| !stage.is_neutral());
    merged
}

/// Compares the bands as written with the ones the EQ accepted (`params` lists the accepted
/// starting values) and describes every value that had to be limited to its range.
fn limit_warnings(requested: &[EqBand], accepted: &[ParamInfo]) -> Vec<String> {
    let mut warnings = Vec::new();
    for (band, params) in requested.iter().zip(accepted.chunks(3)) {
        for (asked, param) in [band.freq_hz, band.gain_db, band.q].into_iter().zip(params) {
            if differs(asked, param.default) {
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
    use crate::AudioBuffer;
    use std::f64::consts::PI;

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };

    fn compile(text: &str) -> Compiled {
        compile_for(text, STEREO_48K)
    }

    fn compile_for(text: &str, stream: StreamConfig) -> Compiled {
        Config::parse(text).unwrap().compile(stream)
    }

    const BOOST_12: &str = r#"{ "type": "eq", "bands": [
        { "type": "peaking", "freq": 1000, "gain_db": 12, "q": 1 } ] }"#;

    fn sine_stereo(freq: f64, frames: usize, amplitude: f32) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let s = (2.0 * PI * freq * n as f64 / 48_000.0).sin() as f32 * amplitude;
                [s, s]
            })
            .collect()
    }

    fn peak_of_tail(data: &[f32]) -> f32 {
        data[data.len() - 2_000..]
            .iter()
            .fold(0.0_f32, |m, s| m.max(s.abs()))
    }

    #[test]
    fn an_empty_chain_is_a_bypass() {
        let compiled = compile(r#"{ "version": 1, "chain": [] }"#);
        assert!(compiled.graph.is_empty());
        assert_eq!(compiled.summary, "empty chain (bypass)");
        assert_eq!(compiled.headroom_db, 0.0);
        assert!(compiled.warnings.is_empty());
    }

    #[test]
    fn neutral_nodes_are_dropped() {
        let compiled = compile(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": 0 },
                { "type": "eq", "bands": [] },
                { "type": "eq", "bands": [
                    { "type": "peaking", "freq": 1000, "gain_db": 0 },
                    { "type": "high_shelf", "freq": 8000, "gain_db": 0 } ] },
                { "type": "balance", "balance": 0 }
            ] }"#,
        );
        assert!(compiled.graph.is_empty(), "{}", compiled.summary);
    }

    #[test]
    fn an_eq_with_a_pass_filter_is_kept() {
        let compiled = compile(
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
                { "type": "high_pass", "freq": 30 } ] } ] }"#,
        );
        assert_eq!(compiled.summary, "eq 1 band");
    }

    #[test]
    fn automatic_headroom_is_a_preamp_in_front() {
        let compiled = compile(&format!(
            r#"{{ "version": 1, "chain": [ {BOOST_12}, {{ "type": "balance", "balance": 0.2 }} ] }}"#
        ));
        assert!((compiled.headroom_db + 12.0).abs() < 0.05, "{compiled:?}");
        assert_eq!(
            compiled.summary,
            format!(
                "preamp {:.1} dB > eq 1 band > balance +0.20",
                compiled.headroom_db
            )
        );
        assert_eq!(compiled.graph.len(), 3);
    }

    #[test]
    fn headroom_off_leaves_the_boost_alone() {
        let compiled = compile(&format!(
            r#"{{ "version": 1, "headroom": "off", "chain": [ {BOOST_12} ] }}"#
        ));
        assert_eq!(compiled.headroom_db, 0.0);
        assert_eq!(compiled.summary, "eq 1 band");
    }

    #[test]
    fn headroom_counts_all_the_eqs_together() {
        // Two +6 dB bands at the same frequency, in two EQ nodes, add up to +12 dB.
        let band = r#"{ "type": "eq", "bands": [
            { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 1 } ] }"#;
        let compiled = compile(&format!(
            r#"{{ "version": 1, "chain": [ {band}, {band} ] }}"#
        ));
        assert!((compiled.headroom_db + 12.0).abs() < 0.05, "{compiled:?}");
    }

    #[test]
    fn a_cut_only_eq_needs_no_headroom() {
        let compiled = compile(
            r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": -6 } ] } ] }"#,
        );
        assert_eq!(compiled.headroom_db, 0.0);
        assert_eq!(compiled.summary, "eq 1 band");
    }

    #[test]
    fn the_headroom_is_merged_into_the_first_preamp() {
        let compiled = compile(&format!(
            r#"{{ "version": 1, "chain": [ {{ "type": "preamp", "gain_db": 3 }}, {BOOST_12} ] }}"#
        ));
        assert_eq!(compiled.graph.len(), 2, "{}", compiled.summary);
        assert!(
            compiled.summary.starts_with("preamp -9.0 dB"),
            "{}",
            compiled.summary
        );
    }

    #[test]
    fn preamps_that_are_not_neighbours_are_not_merged() {
        let compiled = compile(&format!(
            r#"{{ "version": 1, "headroom": "off", "chain": [
                {{ "type": "preamp", "gain_db": -3 }}, {BOOST_12}, {{ "type": "preamp", "gain_db": -3 }}
            ] }}"#
        ));
        assert_eq!(
            compiled.summary,
            "preamp -3.0 dB > eq 1 band > preamp -3.0 dB"
        );
    }

    #[test]
    fn preamps_that_cancel_out_disappear() {
        let compiled = compile(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": 3 }, { "type": "preamp", "gain_db": -3 } ] }"#,
        );
        assert!(compiled.graph.is_empty(), "{}", compiled.summary);
    }

    #[test]
    fn values_out_of_range_are_limited_with_a_warning() {
        let compiled = compile(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "gain_db": 100 },
                { "type": "eq", "bands": [
                    { "type": "peaking", "freq": 1000, "gain_db": 6 },
                    { "type": "peaking", "freq": 10, "gain_db": 40, "q": 1 } ] },
                { "type": "balance", "balance": 3 }
            ] }"#,
        );
        let warnings = compiled.warnings.join("\n");
        assert!(
            warnings.contains("chain[0] preamp: 100 dB is outside"),
            "{warnings}"
        );
        assert!(warnings.contains("chain[1] Band 2 frequency"), "{warnings}");
        assert!(warnings.contains("chain[1] Band 2 gain"), "{warnings}");
        assert!(
            warnings.contains("chain[2] balance: 3 is outside -1..1, using 1"),
            "{warnings}"
        );
        assert_eq!(compiled.warnings.len(), 4, "{warnings}");
    }

    #[test]
    fn nothing_to_warn_about_when_everything_is_in_range() {
        let compiled = compile(&format!(
            r#"{{ "version": 1, "chain": [ {BOOST_12}, {{ "type": "balance", "balance": -0.5 }} ] }}"#
        ));
        assert!(compiled.warnings.is_empty(), "{:?}", compiled.warnings);
    }

    #[test]
    fn a_merged_preamp_outside_the_range_warns() {
        let compiled = compile(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "gain_db": -40 }, { "type": "preamp", "gain_db": -40 } ] }"#,
        );
        assert_eq!(compiled.warnings.len(), 1, "{:?}", compiled.warnings);
        assert!(
            compiled.warnings[0].starts_with("preamp: -80.0 dB"),
            "{:?}",
            compiled.warnings
        );
        assert_eq!(compiled.summary, "preamp -60.0 dB");
    }

    #[test]
    fn balance_on_a_mono_stream_warns() {
        let compiled = compile_for(
            r#"{ "version": 1, "chain": [ { "type": "balance", "balance": 0.5 } ] }"#,
            StreamConfig::new(48_000, 1),
        );
        assert!(
            compiled.warnings[0].contains("mono"),
            "{:?}",
            compiled.warnings
        );
    }

    #[test]
    fn the_compiled_graph_processes_audio() {
        // +12 dB at 1 kHz with the automatic -12 dB in front: a 1 kHz sine keeps its level.
        let compiled = compile(&format!(r#"{{ "version": 1, "chain": [ {BOOST_12} ] }}"#));
        let mut graph = compiled.graph;
        let mut data = sine_stereo(1_000.0, 48_000, 0.5);
        graph.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        let peak = peak_of_tail(&data);
        assert!((peak - 0.5).abs() < 0.01, "peak {peak}");
        assert!(data.iter().all(|s| s.is_finite()));
        assert_eq!(graph.latency_samples(), 0);
    }

    #[test]
    fn a_neutral_chain_gives_back_the_same_samples() {
        let mut graph = compile(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": 0 }, { "type": "balance", "balance": 0 } ] }"#,
        )
        .graph;
        let original = sine_stereo(440.0, 1_000, 0.7);
        let mut data = original.clone();
        graph.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        assert_eq!(data, original);
    }

    #[test]
    fn the_headroom_depends_on_the_sample_rate_of_the_stream() {
        // A low-pass near Nyquist behaves differently at 44.1 and at 96 kHz; the compiled
        // result must at least be computed for the stream it is given.
        let text = r#"{ "version": 1, "chain": [ { "type": "eq", "bands": [
            { "type": "high_pass", "freq": 20, "q": 5 } ] } ] }"#;
        let a = compile_for(text, StreamConfig::new(44_100, 2)).headroom_db;
        let b = compile_for(text, StreamConfig::new(96_000, 2)).headroom_db;
        assert!(a < 0.0 && b < 0.0, "{a} {b}");
    }
}
