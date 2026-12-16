use std::fmt;
use std::time::Instant;

use crate::{AudioBuffer, Change, Effect, StreamConfig};

/// A chain of effects, prepared for one stream format, that processes a block from the first
/// effect to the last.
///
/// It is built off the audio thread (by `Config::compile`) and then handed to the audio
/// thread, which only calls `process`. Changing the stream format means building a new graph.
pub struct Graph {
    effects: Vec<Box<dyn Effect>>,
    stream: StreamConfig,
    /// The config node each effect comes from, when the graph was compiled from a config.
    nodes: Vec<Option<usize>>,
}

impl fmt::Debug for Graph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Graph")
            .field("effects", &self.effects.len())
            .field("stream", &self.stream)
            .finish()
    }
}

impl Graph {
    /// Prepares every effect for `stream`. May allocate: not for the audio thread.
    pub fn from_effects(mut effects: Vec<Box<dyn Effect>>, stream: StreamConfig) -> Self {
        for effect in &mut effects {
            effect.prepare(stream);
        }
        Self {
            effects,
            stream,
            nodes: Vec::new(),
        }
    }

    /// Says which config node each effect comes from (see `Compiled`).
    #[must_use]
    pub fn with_nodes(mut self, nodes: Vec<Option<usize>>) -> Self {
        self.nodes = nodes;
        self
    }

    /// The config node of effect `index`, `None` for one the compiler added or when unknown.
    pub fn node_of(&self, index: usize) -> Option<usize> {
        self.nodes.get(index).copied().flatten()
    }

    /// The latency of effect `index`, in frames.
    pub fn effect_latency(&self, index: usize) -> usize {
        self.effects
            .get(index)
            .map_or(0, |effect| effect.latency_samples())
    }

    /// The format the graph was prepared for.
    pub fn stream(&self) -> StreamConfig {
        self.stream
    }

    pub fn len(&self) -> usize {
        self.effects.len()
    }

    /// An empty graph leaves the audio untouched.
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }

    /// Total latency of the chain, in frames.
    pub fn latency_samples(&self) -> usize {
        self.effects
            .iter()
            .map(|effect| effect.latency_samples())
            .sum()
    }

    /// Clears the memory of every effect (filter state, delay lines).
    pub fn reset(&mut self) {
        for effect in &mut self.effects {
            effect.reset();
        }
    }

    /// Hands a prepared change to the effect it names; a node that does not exist is ignored.
    /// Audio-thread safe when the effects are.
    pub fn apply(&mut self, change: &Change) {
        if let Some(effect) = self.effects.get_mut(change.node) {
            effect.apply_change(&change.change);
        }
    }

    /// Like `process`, and tells `took(index, nanoseconds)` how long each effect took. Two
    /// reads of the clock per effect; audio-thread safe when the effects are.
    pub fn process_timed(&mut self, buf: &mut AudioBuffer<'_>, mut took: impl FnMut(usize, u64)) {
        for (index, effect) in self.effects.iter_mut().enumerate() {
            let started = Instant::now();
            effect.process(buf);
            took(
                index,
                u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX),
            );
        }
    }

    /// Processes the block in place. Audio-thread safe when the effects are.
    pub fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        for effect in &mut self.effects {
            effect.process(buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, ParamChange, ParamInfo, Preamp};

    struct Delay(usize);

    impl Effect for Delay {
        fn prepare(&mut self, _config: StreamConfig) {}
        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }
        fn set_param(&mut self, _index: usize, _value: f32) {}
        fn latency_samples(&self) -> usize {
            self.0
        }
        fn process(&mut self, _buf: &mut AudioBuffer<'_>) {}
    }

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };

    #[test]
    fn an_empty_graph_changes_nothing() {
        let mut graph = Graph::from_effects(Vec::new(), STEREO_48K);
        assert!(graph.is_empty());
        let mut data = [0.5_f32, -0.5, 0.25, -0.25];
        graph.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        assert_eq!(data, [0.5, -0.5, 0.25, -0.25]);
    }

    #[test]
    fn effects_run_in_order() {
        // -6.0206 dB twice: every sample is divided by four.
        let effects: Vec<Box<dyn Effect>> = vec![
            Box::new(Preamp::new(-6.0206)),
            Box::new(Preamp::new(-6.0206)),
        ];
        let mut graph = Graph::from_effects(effects, STEREO_48K);
        assert_eq!(graph.len(), 2);
        let mut data = [1.0_f32; 4];
        graph.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        for sample in data {
            assert!((sample - 0.25).abs() < 1e-4, "{sample}");
        }
    }

    #[test]
    fn latencies_add_up() {
        let effects: Vec<Box<dyn Effect>> = vec![Box::new(Delay(32)), Box::new(Delay(10))];
        let graph = Graph::from_effects(effects, STEREO_48K);
        assert_eq!(graph.latency_samples(), 42);
        assert_eq!(graph.stream(), STEREO_48K);
    }

    #[test]
    fn a_change_reaches_only_the_node_it_names() {
        let effects: Vec<Box<dyn Effect>> =
            vec![Box::new(Preamp::new(0.0)), Box::new(Preamp::new(0.0))];
        let mut graph = Graph::from_effects(effects, STEREO_48K);
        graph.apply(&Change {
            node: 1,
            change: ParamChange::preamp(-6.0206),
        });
        // A node that does not exist is ignored.
        graph.apply(&Change {
            node: 9,
            change: ParamChange::preamp(-60.0),
        });
        let mut data = vec![1.0_f32; 2 * 960];
        graph.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        assert!((data[data.len() - 1] - 0.5).abs() < 1e-3);
    }
}
