use crate::config::{Config, Headroom, Node};
use crate::{
    Balance, Change, Effect, EqBand, Graph, ParamChange, ParamInfo, ParametricEq, Preamp,
    StreamConfig,
};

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

const LOUDNESS_LOW_HZ: f32 = 50.0;
const LOUDNESS_HIGH_HZ: f32 = 10_000.0;
const LOUDNESS_POINTS: usize = 80;

/// A node after its values were limited to their ranges.
#[derive(Debug, Clone)]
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

/// The chain a config boils down to for one stream, before any effect is prepared: the
/// stages that remain after neutral ones were dropped, the headroom added and the preamps
/// merged. Two plans can be compared to see whether a config change only moves values (and
/// can be sent as prepared changes) or changes which nodes exist (and needs a new graph).
#[derive(Debug, Clone)]
pub(crate) struct Plan {
    stages: Vec<Stage>,
    /// The node of the config each stage comes from (`None`: added by the compiler, like the
    /// headroom). Merged preamps count for the first of them.
    nodes: Vec<Option<usize>>,
    stream: StreamConfig,
    warnings: Vec<String>,
    headroom_db: f32,
    summary: String,
}

impl Plan {
    /// Prepares the effects and builds the graph. Not for the audio thread.
    pub(crate) fn compile(&self) -> Compiled {
        let effects = self
            .stages
            .iter()
            .cloned()
            .map(Stage::into_effect)
            .collect();
        Compiled {
            graph: Graph::from_effects(effects, self.stream).with_nodes(self.nodes.clone()),
            warnings: self.warnings.clone(),
            headroom_db: self.headroom_db,
            summary: self.summary.clone(),
        }
    }

    /// The prepared changes that turn a graph built from `self` into one built from `newer`,
    /// in node order. `None` when more than values differ (another stream, other nodes, a band
    /// of another type or another number of bands): then a new graph is needed.
    pub(crate) fn diff(&self, newer: &Plan) -> Option<Vec<Change>> {
        if self.stream != newer.stream || self.stages.len() != newer.stages.len() {
            return None;
        }
        let sample_rate = self.stream.sample_rate;
        let mut changes = Vec::new();
        for (node, (old, new)) in self.stages.iter().zip(&newer.stages).enumerate() {
            match (old, new) {
                (Stage::Preamp(old), Stage::Preamp(new)) => {
                    if differs(*old, *new) {
                        changes.push(Change {
                            node,
                            change: ParamChange::preamp(*new),
                        });
                    }
                }
                (Stage::Balance(old), Stage::Balance(new)) => {
                    if differs(*old, *new) {
                        changes.push(Change {
                            node,
                            change: ParamChange::balance(*new),
                        });
                    }
                }
                (Stage::Eq(old), Stage::Eq(new)) => {
                    let (old, new) = (old.bands(), new.bands());
                    if old.len() != new.len() || old.iter().zip(new).any(|(a, b)| a.kind != b.kind)
                    {
                        return None;
                    }
                    for (band, (old, new)) in old.iter().zip(new).enumerate() {
                        if old != new {
                            changes.push(Change {
                                node,
                                change: ParamChange::eq_band(band, *new, sample_rate),
                            });
                        }
                    }
                }
                _ => return None,
            }
        }
        Some(changes)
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
        self.plan(stream).compile()
    }

    /// Everything `compile` does except preparing the effects.
    pub(crate) fn plan(&self, stream: StreamConfig) -> Plan {
        let mut warnings = Vec::new();
        let (stages, node_of) = self.stages(stream, &mut warnings);
        let (mut stages, mut nodes): (Vec<Stage>, Vec<Option<usize>>) = stages
            .into_iter()
            .zip(node_of)
            .filter(|(stage, _)| !stage.is_neutral())
            .map(|(stage, node)| (stage, Some(node)))
            .unzip();

        let headroom_db = match self.headroom {
            Headroom::Auto => headroom_db(&stages, stream),
            Headroom::Off => 0.0,
        };
        if headroom_db != 0.0 {
            stages.insert(0, Stage::Preamp(headroom_db));
            nodes.insert(0, None);
        }

        let (stages, nodes) = merge_preamps(stages, nodes, &mut warnings);
        let summary = if stages.is_empty() {
            "empty chain (bypass)".to_string()
        } else {
            stages
                .iter()
                .map(Stage::describe)
                .collect::<Vec<_>>()
                .join(" > ")
        };

        Plan {
            stages,
            nodes,
            stream,
            warnings,
            headroom_db,
            summary,
        }
    }

    /// How much louder (positive) or quieter (negative) the chain makes typical music, in dB:
    /// the preamps, the EQ curves and the automatic headroom added up, and averaged over the
    /// frequencies with the same weight for every octave between 50 Hz and 10 kHz (the way
    /// pink noise spreads its energy). For comparing two settings by loudness (D-84); an
    /// estimate, not a measurement, and not for the audio thread.
    pub fn estimated_gain_db(&self, sample_rate: u32) -> f32 {
        let stream = StreamConfig::new(sample_rate, 2);
        let plan = self.plan(stream);
        let freqs: Vec<f32> = (0..LOUDNESS_POINTS)
            .map(|i| {
                let octaves = (LOUDNESS_HIGH_HZ / LOUDNESS_LOW_HZ).log2();
                LOUDNESS_LOW_HZ * (octaves * i as f32 / (LOUDNESS_POINTS - 1) as f32).exp2()
            })
            .collect();
        let mut total = vec![0.0_f32; freqs.len()];
        for stage in &plan.stages {
            match stage {
                Stage::Preamp(gain_db) => total.iter_mut().for_each(|db| *db += gain_db),
                Stage::Eq(eq) => {
                    for (db, add) in total.iter_mut().zip(eq.response_db(&freqs, sample_rate)) {
                        *db += add;
                    }
                }
                Stage::Balance(_) => {}
            }
        }
        let power: f32 = total.iter().map(|db| 10.0_f32.powf(db / 10.0)).sum();
        10.0 * (power / total.len() as f32).log10()
    }

    /// One stage per node, with every value limited to its range (and a warning for each
    /// value that had to be).
    fn stages(&self, stream: StreamConfig, warnings: &mut Vec<String>) -> (Vec<Stage>, Vec<usize>) {
        let mut stages = Vec::with_capacity(self.chain.len());
        let mut nodes = Vec::with_capacity(self.chain.len());
        for (index, node) in self.chain.iter().enumerate() {
            if node.bypassed() {
                continue;
            }
            let at = format!("chain[{index}]");
            match node {
                Node::Preamp { gain_db, .. } => {
                    let accepted = Preamp::new(*gain_db).gain_db();
                    if differs(*gain_db, accepted) {
                        warnings.push(format!(
                            "{at} preamp: {gain_db} dB is outside the allowed range, \
                             using {accepted} dB"
                        ));
                    }
                    stages.push(Stage::Preamp(accepted));
                }
                Node::Eq { bands, .. } => {
                    let requested: Vec<EqBand> =
                        bands.iter().map(crate::config::Band::to_eq_band).collect();
                    let eq = ParametricEq::new(requested.clone());
                    for warning in limit_warnings(&requested, &eq.params()) {
                        warnings.push(format!("{at} {warning}"));
                    }
                    stages.push(Stage::Eq(eq));
                }
                Node::Balance { balance, .. } => {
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
            nodes.push(index);
        }
        (stages, nodes)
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
fn merge_preamps(
    stages: Vec<Stage>,
    nodes: Vec<Option<usize>>,
    warnings: &mut Vec<String>,
) -> (Vec<Stage>, Vec<Option<usize>>) {
    let mut merged: Vec<Stage> = Vec::with_capacity(stages.len());
    let mut merged_nodes: Vec<Option<usize>> = Vec::with_capacity(stages.len());
    for (stage, node) in stages.into_iter().zip(nodes) {
        match (merged.last_mut(), stage) {
            (Some(Stage::Preamp(total)), Stage::Preamp(gain_db)) => {
                *total += gain_db;
                // The headroom has no node: a preamp merged into it is the one that counts.
                if let Some(first) = merged_nodes.last_mut()
                    && first.is_none()
                {
                    *first = node;
                }
            }
            (_, stage) => {
                merged.push(stage);
                merged_nodes.push(node);
            }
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
    let (merged, merged_nodes) = merged
        .into_iter()
        .zip(merged_nodes)
        .filter(|(stage, _)| !stage.is_neutral())
        .unzip();
    (merged, merged_nodes)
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

    // --- plans and what differs between two of them (live parameters, D-47) ---

    fn plan(text: &str) -> Plan {
        Config::parse(text).unwrap().plan(STEREO_48K)
    }

    fn one_band(gain_db: f32) -> String {
        format!(
            r#"{{ "version": 1, "headroom": "off", "chain": [
                {{ "type": "preamp", "gain_db": -3 }},
                {{ "type": "eq", "bands": [
                    {{ "type": "peaking", "freq": 1000, "gain_db": {gain_db}, "q": 1 }} ] }}
            ] }}"#
        )
    }

    #[test]
    fn two_equal_plans_differ_in_nothing() {
        let changes = plan(&one_band(6.0)).diff(&plan(&one_band(6.0)));
        assert_eq!(changes, Some(Vec::new()));
    }

    #[test]
    fn a_new_preamp_gain_is_one_prepared_change_for_that_node() {
        let older = plan(&one_band(6.0));
        let newer = plan(&one_band(6.0).replace("-3", "-9"));
        let changes = older.diff(&newer).unwrap();
        assert_eq!(
            changes,
            [Change {
                node: 0,
                change: ParamChange::preamp(-9.0)
            }]
        );
    }

    #[test]
    fn a_new_band_gain_is_one_prepared_change_with_its_coefficients() {
        let changes = plan(&one_band(6.0)).diff(&plan(&one_band(3.0))).unwrap();
        assert_eq!(
            changes,
            [Change {
                node: 1,
                change: ParamChange::eq_band(0, EqBand::peaking(1_000.0, 3.0, 1.0), 48_000)
            }]
        );
    }

    #[test]
    fn automatic_headroom_follows_a_live_band_gain() {
        let text = |gain_db: f32| {
            format!(
                r#"{{ "version": 1, "chain": [ {{ "type": "eq", "bands": [
                    {{ "type": "peaking", "freq": 1000, "gain_db": {gain_db}, "q": 1 }} ] }} ] }}"#
            )
        };
        let changes = plan(&text(12.0)).diff(&plan(&text(6.0))).unwrap();
        let nodes: Vec<usize> = changes.iter().map(|c| c.node).collect();
        assert_eq!(nodes, [0, 1], "the headroom preamp and the band");
        match changes[0].change {
            ParamChange::PreampGain { gain_db, .. } => {
                assert!((gain_db + 6.0).abs() < 0.05, "{gain_db}")
            }
            other => panic!("not a preamp change: {other:?}"),
        }
    }

    #[test]
    fn a_change_of_structure_has_no_prepared_changes() {
        // A band that becomes active changes which nodes exist.
        let flat = plan(&one_band(0.0));
        let boosted = plan(&one_band(6.0));
        assert_eq!(flat.diff(&boosted), None);
        // More bands.
        let two = plan(
            r#"{ "version": 1, "headroom": "off", "chain": [ { "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 6 },
                { "type": "peaking", "freq": 2000, "gain_db": 6 } ] } ] }"#,
        );
        assert_eq!(boosted.diff(&two), None);
        // Another kind of band in the same place.
        let shelf = plan(
            r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "gain_db": -3 },
                { "type": "eq", "bands": [ { "type": "low_shelf", "freq": 1000, "gain_db": 6 } ] }
            ] }"#,
        );
        assert_eq!(boosted.diff(&shelf), None);
    }

    #[test]
    fn a_plan_compiles_to_the_same_graph_as_the_config_does() {
        let text = one_band(6.0);
        let compiled = plan(&text).compile();
        let direct = compile(&text);
        assert_eq!(compiled.summary, direct.summary);
        assert_eq!(compiled.graph.len(), direct.graph.len());
    }

    #[test]
    fn the_estimated_gain_of_an_empty_chain_is_zero_and_a_preamp_is_its_gain() {
        let empty = Config::parse(r#"{ "version": 1, "chain": [] }"#).unwrap();
        assert!(empty.estimated_gain_db(48_000).abs() < 1e-4);
        let preamp =
            Config::parse(r#"{ "version": 1, "chain": [ { "type": "preamp", "gain_db": -6 } ] }"#)
                .unwrap();
        assert!((preamp.estimated_gain_db(48_000) + 6.0).abs() < 1e-3);
    }

    #[test]
    fn a_bypassed_node_does_not_count_in_the_estimated_gain() {
        let config = Config::parse(
            r#"{ "version": 1, "chain": [
                { "type": "preamp", "gain_db": 9, "bypass": true } ] }"#,
        )
        .unwrap();
        assert!(config.estimated_gain_db(48_000).abs() < 1e-4);
    }

    #[test]
    fn the_estimated_gain_includes_the_automatic_headroom_that_a_boost_costs() {
        let text = |headroom: &str| {
            format!(r#"{{ "version": 1, "headroom": "{headroom}", "chain": [ {BOOST_12} ] }}"#)
        };
        let off = Config::parse(&text("off"))
            .unwrap()
            .estimated_gain_db(48_000);
        let auto_config = Config::parse(&text("auto")).unwrap();
        let auto = auto_config.estimated_gain_db(48_000);
        let headroom = auto_config.compile(STEREO_48K).headroom_db;
        // A 12 dB bump at 1 kHz, Q 1, is heard as a boost, but less than its peak.
        assert!(off > 1.0 && off < 12.0, "{off}");
        assert!(
            (auto - (off + headroom)).abs() < 0.01,
            "{auto} {off} {headroom}"
        );
        assert!(auto < 0.0, "{auto}");
    }

    #[test]
    fn a_boost_in_the_bass_below_the_band_counts_less_than_one_in_the_middle() {
        let eq = |freq: u32| {
            Config::parse(&format!(
                r#"{{ "version": 1, "headroom": "off", "chain": [ {{ "type": "eq", "bands": [
                    {{ "type": "peaking", "freq": {freq}, "gain_db": 6, "q": 1 }} ] }} ] }}"#
            ))
            .unwrap()
            .estimated_gain_db(48_000)
        };
        assert!(eq(1000) > eq(25));
    }

    fn nodes_of(text: &str) -> Vec<Option<usize>> {
        let compiled = compile(text);
        (0..compiled.graph.len())
            .map(|stage| compiled.graph.node_of(stage))
            .collect()
    }

    #[test]
    fn every_stage_knows_the_node_it_comes_from_and_the_headroom_joins_the_next_preamp() {
        let text = format!(
            r#"{{ "version": 1, "chain": [
                {{ "type": "preamp", "gain_db": -3 }},
                {BOOST_12},
                {{ "type": "balance", "balance": 0.5 }} ] }}"#
        );
        // The headroom (merged into the preamp that follows it), eq, balance.
        assert_eq!(nodes_of(&text), [Some(0), Some(1), Some(2)]);
    }

    #[test]
    fn dropped_nodes_leave_no_stage_and_merged_preamps_count_for_the_first() {
        let text = r#"{ "version": 1, "headroom": "off", "chain": [
                { "type": "preamp", "gain_db": -3 },
                { "type": "preamp", "gain_db": -2 },
                { "type": "balance", "balance": 0 },
                { "type": "preamp", "gain_db": 9, "bypass": true },
                { "type": "balance", "balance": 0.5 } ] }"#;
        // The two preamps merge into node 0; the centred balance and the bypassed preamp
        // are gone.
        assert_eq!(nodes_of(text), [Some(0), Some(4)]);
    }
}
