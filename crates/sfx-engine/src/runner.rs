//! The audio-thread side of the engine: runs the active [`Graph`] on every block, swaps it for
//! a new one without a click, and falls back to the unprocessed sound when something looks
//! wrong. Decisions: D-38 (swap, crossfade) and D-39 (safety nets).
//!
//! Nothing here allocates, locks or can panic once the `Runner` is built: the buffers are
//! sized up front, graphs and prepared parameter changes (D-47) travel to the audio thread in
//! one lock-free queue (`rtrb`), so a change always lands on the graph it was prepared for, and
//! a graph that is no longer used goes back through a second queue to be freed on the control
//! thread.

use rtrb::{Consumer, Producer, PushError, RingBuffer};

use std::time::Instant;

use crate::{AudioBuffer, Change, CostWriter, Graph, StreamConfig, TapWriter};

/// Length of the crossfade between the old and the new graph.
const FADE_MS: f64 = 20.0;
/// An output sample above this (+12 dBFS), or not a number, trips the bypass.
const PEAK_LIMIT: f32 = 4.0;
/// An output quieter than this (-120 dB) counts as silence.
const SILENCE_PEAK: f32 = 1e-6;
/// How many silent blocks in a row (zero input, silent output) before processing is skipped.
const QUIET_BLOCKS_BEFORE_SKIP: u32 = 2;
/// Room in the queue back to the control thread.
const QUEUE_SLOTS: usize = 8;
/// Room in the queue to the audio thread: a dragged slider sends one change per 16 ms or so,
/// and a change can wait behind a crossfade of 20 ms.
const MESSAGE_SLOTS: usize = 256;

/// How many channels have a meter; the rest of a surround stream is not measured.
pub const METERED_CHANNELS: usize = 8;

/// Peak and rms of the last block per channel, as it came in and as it went out.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Levels {
    pub in_peak: [f32; METERED_CHANNELS],
    pub in_rms: [f32; METERED_CHANNELS],
    pub out_peak: [f32; METERED_CHANNELS],
    pub out_rms: [f32; METERED_CHANNELS],
}

/// Measures `samples` (interleaved) into `peak` and `rms`; channels beyond the arrays are
/// skipped and metered channels the block does not have are set to zero.
fn measure(
    samples: &[f32],
    channels: usize,
    peak: &mut [f32; METERED_CHANNELS],
    rms: &mut [f32; METERED_CHANNELS],
) {
    *peak = [0.0; METERED_CHANNELS];
    *rms = [0.0; METERED_CHANNELS];
    if channels == 0 {
        return;
    }
    let mut sum_squares = [0.0_f32; METERED_CHANNELS];
    for frame in samples.chunks_exact(channels) {
        for ((&sample, peak), sum) in frame.iter().zip(peak.iter_mut()).zip(&mut sum_squares) {
            *peak = peak.max(sample.abs());
            *sum += sample * sample;
        }
    }
    let frames = (samples.len() / channels).max(1) as f32;
    for (rms, sum) in rms.iter_mut().zip(sum_squares) {
        *rms = (sum / frames).sqrt();
    }
}

/// What the control thread sends to the audio thread, in order.
#[derive(Debug)]
enum Message {
    Graph(Graph),
    Change(Change),
}

/// Counters for the log; the audio thread only increments them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunnerStats {
    /// Blocks seen (a long host block counts once per piece).
    pub blocks: u64,
    /// Graphs swapped in.
    pub swaps: u64,
    /// Prepared parameter changes applied to the running graph.
    pub changes: u64,
    /// Times the output was NaN or too loud and the block was replaced by the input.
    pub trips: u64,
    /// Blocks skipped because the sound was silent.
    pub skipped_silent: u64,
    /// Blocks whose input was not a usable signal (NaN or absurdly loud) and went through.
    pub bad_input: u64,
    /// Graphs sent back unused because they were built for another stream format.
    pub rejected: u64,
    /// Graphs that could not be sent back and were leaked instead of freed on this thread.
    /// Should stay 0.
    pub leaked: u64,
}

/// What the fade starts from: the old graph, or the unprocessed input.
#[derive(Debug)]
struct Fade {
    from: Option<Graph>,
    /// Frames of the fade already done.
    pos: usize,
}

/// Runs the active graph on the audio thread.
#[derive(Debug)]
pub struct Runner {
    stream: StreamConfig,
    /// Samples (not frames) of the biggest piece processed at once.
    max_samples: usize,
    fade_frames: usize,
    /// The graph in use; `None` until the first one arrives (the audio passes unchanged).
    current: Option<Graph>,
    fade: Option<Fade>,
    /// The safety net fired: the audio passes unchanged until a new graph arrives.
    tripped: bool,
    /// Input and output are silent: `process` is skipped until the input is not zero.
    silent: bool,
    quiet_blocks: u32,
    incoming: Consumer<Message>,
    outgoing: Producer<Graph>,
    /// A copy of the block as it came in (to restore it, and to feed the fade).
    dry: Vec<f32>,
    /// The old graph's output while fading.
    scratch: Vec<f32>,
    stats: RunnerStats,
    levels: Levels,
    /// Where the samples for the spectrum go while a window wants them (D-83).
    tap: Option<TapWriter>,
    /// Where the timings go while a window wants them (D-85).
    cost: Option<CostWriter>,
    /// The graph in use changed since `cost` was told what its stages are.
    cost_stale: bool,
}

/// The control-thread end: hands new graphs to the `Runner` and frees the old ones.
#[derive(Debug)]
pub struct GraphSender {
    to_audio: Producer<Message>,
    from_audio: Consumer<Graph>,
}

impl GraphSender {
    /// Offers a new graph. It is taken up at the next block, once any fade in progress has
    /// ended. Gives the graph back when the queue is full.
    pub fn send(&mut self, graph: Graph) -> Result<(), Graph> {
        self.collect_retired();
        // This is the only producer, so a queue seen not full stays so until we push.
        if self.to_audio.is_full() {
            return Err(graph);
        }
        match self.to_audio.push(Message::Graph(graph)) {
            Err(PushError::Full(Message::Graph(graph))) => Err(graph),
            _ => Ok(()),
        }
    }

    /// Offers a prepared change for the node of the graph sent last (or of the running graph
    /// when none is waiting). It is applied at the next block, in order after everything sent
    /// before it. Gives the change back when the queue is full; the caller then sends a whole
    /// new graph instead.
    pub fn send_change(&mut self, change: Change) -> Result<(), Change> {
        if self.to_audio.is_full() {
            return Err(change);
        }
        match self.to_audio.push(Message::Change(change)) {
            Err(PushError::Full(Message::Change(change))) => Err(change),
            _ => Ok(()),
        }
    }

    /// Drops the graphs the audio thread has finished with; returns how many.
    pub fn collect_retired(&mut self) -> usize {
        let mut count = 0;
        while let Ok(graph) = self.from_audio.pop() {
            drop(graph);
            count += 1;
        }
        count
    }
}

impl Runner {
    /// Creates the runner for `stream`. Blocks longer than `max_frames` are processed in
    /// pieces. `initial` is used from the first block, without a fade (a graph built for
    /// another stream is ignored). Allocates: call it when the stream is locked, not per block.
    pub fn new(
        stream: StreamConfig,
        max_frames: usize,
        initial: Option<Graph>,
    ) -> (Self, GraphSender) {
        let (to_audio, incoming) = RingBuffer::new(MESSAGE_SLOTS);
        let (outgoing, from_audio) = RingBuffer::new(QUEUE_SLOTS);
        let max_samples = max_frames.max(1) * stream.channels;
        let fade_frames =
            ((f64::from(stream.sample_rate) * FADE_MS / 1000.0).round() as usize).max(1);
        let runner = Self {
            stream,
            max_samples,
            fade_frames,
            current: initial.filter(|graph| graph.stream() == stream),
            fade: None,
            tripped: false,
            silent: false,
            quiet_blocks: 0,
            incoming,
            outgoing,
            dry: vec![0.0; max_samples],
            scratch: vec![0.0; max_samples],
            stats: RunnerStats::default(),
            levels: Levels::default(),
            tap: None,
            cost: None,
            cost_stale: true,
        };
        (
            runner,
            GraphSender {
                to_audio,
                from_audio,
            },
        )
    }

    /// Lets the runner copy its input and output to the spectrum while the reader asks for it.
    /// Call it before the audio starts: it replaces any earlier tap.
    pub fn set_spectrum_tap(&mut self, tap: TapWriter) {
        self.tap = Some(tap);
    }

    pub fn stats(&self) -> RunnerStats {
        self.stats
    }

    /// The levels of the last block (of the last piece, for a long host block).
    pub fn levels(&self) -> &Levels {
        &self.levels
    }

    /// True after NaN or a too-loud output: the audio passes unchanged until a new graph
    /// arrives.
    pub fn is_tripped(&self) -> bool {
        self.tripped
    }

    /// Latency of the graph in use, in frames (0 while there is none).
    pub fn latency_samples(&self) -> usize {
        self.current.as_ref().map_or(0, Graph::latency_samples)
    }

    /// Processes the block in place. A buffer with another channel count than the stream is
    /// left alone.
    pub fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        if buf.channels() != self.stream.channels || self.max_samples == 0 {
            return;
        }
        for piece in buf.samples_mut().chunks_mut(self.max_samples) {
            self.process_piece(piece);
        }
    }

    /// Lets the runner time its blocks and effects while the reader asks for it.
    pub fn set_cost_tap(&mut self, cost: CostWriter) {
        self.cost = Some(cost);
        self.cost_stale = true;
    }

    fn process_piece(&mut self, block: &mut [f32]) {
        let timed = self.cost.as_ref().is_some_and(CostWriter::wanted);
        let started = timed.then(Instant::now);
        if timed && self.cost_stale {
            if let (Some(cost), Some(current)) = (self.cost.as_ref(), self.current.as_ref()) {
                cost.describe(current);
            }
            self.cost_stale = false;
        }
        self.process_piece_measured(block, timed);
        if let (Some(started), Some(cost)) = (started, self.cost.as_ref()) {
            let ns = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            cost.add_block(ns, (block.len() / self.stream.channels.max(1)) as u64);
        }
    }

    fn process_piece_measured(&mut self, block: &mut [f32], timed: bool) {
        let channels = self.stream.channels;
        let tapping = self.tap.as_ref().is_some_and(TapWriter::wanted);
        if tapping && let Some(tap) = self.tap.as_mut() {
            tap.push_input(block, channels);
        }
        // Skipped silence stays silent, so there is nothing to measure.
        if self.silent && block.iter().all(|&sample| sample == 0.0) {
            self.levels = Levels::default();
            self.process_piece_unmetered(block, timed);
        } else {
            let levels = &mut self.levels;
            measure(block, channels, &mut levels.in_peak, &mut levels.in_rms);
            self.process_piece_unmetered(block, timed);
            let levels = &mut self.levels;
            measure(block, channels, &mut levels.out_peak, &mut levels.out_rms);
        }
        if tapping && let Some(tap) = self.tap.as_mut() {
            tap.push_output(block, channels);
        }
    }

    fn process_piece_unmetered(&mut self, block: &mut [f32], timed: bool) {
        self.stats.blocks += 1;
        self.take_messages();

        let n = block.len();
        let channels = self.stream.channels;
        let Some(input_is_zero) = scan_input(block) else {
            // Not a usable signal: feeding it to the filters would poison their state.
            self.stats.bad_input += 1;
            return;
        };
        if self.tripped {
            return;
        }
        let (Some(dry), Some(scratch)) = (self.dry.get_mut(..n), self.scratch.get_mut(..n)) else {
            return;
        };
        dry.copy_from_slice(block);

        let mut fading = false;
        if let Some(fade) = self.fade.as_mut() {
            fading = true;
            scratch.copy_from_slice(dry);
            if let Some(old) = fade.from.as_mut() {
                run(old, scratch, channels, None);
            }
            if let Some(new) = self.current.as_mut() {
                run(new, block, channels, self.cost.as_ref().filter(|_| timed));
            }
            mix(block, scratch, fade.pos, self.fade_frames, channels);
            fade.pos += n / channels;
        } else if let Some(current) = self.current.as_mut() {
            if self.silent && input_is_zero {
                self.stats.skipped_silent += 1;
                return;
            }
            run(
                current,
                block,
                channels,
                self.cost.as_ref().filter(|_| timed),
            );
        } else {
            return;
        }

        let Some(peak) = peak_if_healthy(block) else {
            block.copy_from_slice(dry);
            self.trip();
            return;
        };
        if fading {
            self.finish_fade_if_done();
        } else {
            self.track_silence(input_is_zero, peak);
        }
    }

    /// Takes what the control thread sent, in order: prepared changes go to the newest graph
    /// (the one in use, or the one fading in), and a new graph is taken when nothing else is
    /// going on.
    fn take_messages(&mut self) {
        loop {
            let is_change = match self.incoming.peek() {
                Ok(Message::Change(_)) => true,
                Ok(Message::Graph(_)) => false,
                Err(_) => return,
            };
            if is_change {
                if let Ok(Message::Change(change)) = self.incoming.pop()
                    && let Some(current) = self.current.as_mut()
                {
                    current.apply(&change);
                    self.stats.changes += 1;
                }
                continue;
            }
            // Two free slots in the way back: a swap sends back at most two graphs (a stale one
            // now, the old one when the fade ends), and they must never be freed here.
            if self.fade.is_some() || self.outgoing.slots() < 2 {
                return;
            }
            let Ok(Message::Graph(new)) = self.incoming.pop() else {
                return;
            };
            self.start_swap(new);
        }
    }

    fn start_swap(&mut self, new: Graph) {
        if new.stream() != self.stream {
            self.stats.rejected += 1;
            self.retire(new);
            return;
        }

        let old = self.current.replace(new);
        self.cost_stale = true;
        // After a trip the old graph is stale; the audio was passing unchanged, so the fade
        // starts from the input.
        let from = if self.tripped {
            if let Some(stale) = old {
                self.retire(stale);
            }
            None
        } else {
            old
        };
        self.tripped = false;
        self.silent = false;
        self.quiet_blocks = 0;
        self.fade = Some(Fade { from, pos: 0 });
        self.stats.swaps += 1;
    }

    fn finish_fade_if_done(&mut self) {
        let done = self
            .fade
            .as_ref()
            .is_some_and(|fade| fade.pos >= self.fade_frames);
        if !done {
            return;
        }
        if let Some(Fade {
            from: Some(old), ..
        }) = self.fade.take()
        {
            self.retire(old);
        }
        self.quiet_blocks = 0;
    }

    /// The output was NaN or too loud: the caller has already put the input back in the
    /// block. The audio passes unchanged until a new graph arrives.
    fn trip(&mut self) {
        self.stats.trips += 1;
        self.tripped = true;
        self.silent = false;
        self.quiet_blocks = 0;
        if let Some(Fade {
            from: Some(old), ..
        }) = self.fade.take()
        {
            self.retire(old);
        }
        if let Some(current) = self.current.as_mut() {
            current.reset();
        }
    }

    /// Zero input and a silent output twice in a row: stop processing until sound returns.
    fn track_silence(&mut self, input_is_zero: bool, output_peak: f32) {
        if !(input_is_zero && output_peak < SILENCE_PEAK) {
            self.quiet_blocks = 0;
            self.silent = false;
            return;
        }
        self.quiet_blocks += 1;
        if self.quiet_blocks >= QUIET_BLOCKS_BEFORE_SKIP && !self.silent {
            self.silent = true;
            if let Some(current) = self.current.as_mut() {
                current.reset();
            }
        }
    }

    /// Sends a graph back to the control thread to be freed there.
    fn retire(&mut self, graph: Graph) {
        if let Err(PushError::Full(graph)) = self.outgoing.push(graph) {
            // Cannot happen (`take_new_graph` keeps two slots free); leaking is better than
            // running a destructor on the audio thread.
            self.stats.leaked += 1;
            std::mem::forget(graph);
        }
    }
}

fn run(graph: &mut Graph, samples: &mut [f32], channels: usize, cost: Option<&CostWriter>) {
    if let Ok(mut buf) = AudioBuffer::new(samples, channels) {
        match cost {
            Some(cost) => graph.process_timed(&mut buf, |stage, ns| cost.add_stage(stage, ns)),
            None => graph.process(&mut buf),
        }
    }
}

/// A real number that is not beyond `PEAK_LIMIT`.
fn is_usable(sample: f32) -> bool {
    sample.is_finite() && sample.abs() <= PEAK_LIMIT
}

/// `Some(true)` for a block of zeros, `Some(false)` for any other usable block, `None` when it
/// holds NaN, infinity or a sample beyond `PEAK_LIMIT`.
fn scan_input(samples: &[f32]) -> Option<bool> {
    let mut all_zero = true;
    for &sample in samples {
        if !is_usable(sample) {
            return None;
        }
        if sample != 0.0 {
            all_zero = false;
        }
    }
    Some(all_zero)
}

/// The largest absolute sample, or `None` when the block holds NaN, infinity or a sample
/// beyond `PEAK_LIMIT`.
fn peak_if_healthy(samples: &[f32]) -> Option<f32> {
    let mut peak = 0.0_f32;
    for &sample in samples {
        if !is_usable(sample) {
            return None;
        }
        peak = peak.max(sample.abs());
    }
    Some(peak)
}

/// Blends `block` (the new graph's output) with `old` (the old graph's output): from all old
/// at frame `done` to all new at frame `fade_frames`, in a straight line.
fn mix(block: &mut [f32], old: &[f32], done: usize, fade_frames: usize, channels: usize) {
    let step = 1.0 / fade_frames as f32;
    let frames = block
        .chunks_exact_mut(channels)
        .zip(old.chunks_exact(channels));
    for (index, (new_frame, old_frame)) in frames.enumerate() {
        let new_share = ((done + index + 1) as f32 * step).min(1.0);
        for (new, old) in new_frame.iter_mut().zip(old_frame) {
            *new = *new * new_share + *old * (1.0 - new_share);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Change, Effect, EqBand, ParamChange, ParamInfo, ParametricEq, Preamp};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, ThreadId};

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };
    /// One 10 ms block, and the fade (20 ms) is two of them.
    const BLOCK_FRAMES: usize = 480;

    fn gain_graph(db: f32) -> Graph {
        Graph::from_effects(vec![Box::new(Preamp::new(db))], STEREO_48K)
    }

    fn runner_with(initial: Option<Graph>) -> (Runner, GraphSender) {
        Runner::new(STEREO_48K, BLOCK_FRAMES, initial)
    }

    /// Runs `data` through the runner in 10 ms blocks.
    fn run_all(runner: &mut Runner, data: &mut [f32]) {
        for block in data.chunks_mut(BLOCK_FRAMES * 2) {
            runner.process(&mut AudioBuffer::new(block, 2).unwrap());
        }
    }

    fn dc(frames: usize, level: f32) -> Vec<f32> {
        vec![level; frames * 2]
    }

    /// An effect that counts what is done to it, can produce NaN, and notes which thread
    /// dropped it.
    struct Probe {
        calls: Arc<AtomicUsize>,
        resets: Arc<AtomicUsize>,
        nan_on_call: Option<usize>,
        latency: usize,
        dropped_on: Option<Arc<Mutex<Option<ThreadId>>>>,
    }

    struct Counters {
        calls: Arc<AtomicUsize>,
        resets: Arc<AtomicUsize>,
    }

    impl Counters {
        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
        fn resets(&self) -> usize {
            self.resets.load(Ordering::Relaxed)
        }
    }

    fn probe() -> (Probe, Counters) {
        let calls = Arc::new(AtomicUsize::new(0));
        let resets = Arc::new(AtomicUsize::new(0));
        let probe = Probe {
            calls: Arc::clone(&calls),
            resets: Arc::clone(&resets),
            nan_on_call: None,
            latency: 0,
            dropped_on: None,
        };
        (probe, Counters { calls, resets })
    }

    impl Effect for Probe {
        fn prepare(&mut self, _config: StreamConfig) {}
        fn reset(&mut self) {
            self.resets.fetch_add(1, Ordering::Relaxed);
        }
        fn params(&self) -> Vec<ParamInfo> {
            Vec::new()
        }
        fn set_param(&mut self, _index: usize, _value: f32) {}
        fn latency_samples(&self) -> usize {
            self.latency
        }
        fn process(&mut self, buf: &mut AudioBuffer<'_>) {
            let call = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
            if self.nan_on_call == Some(call) {
                buf.samples_mut()[0] = f32::NAN;
            }
        }
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            if let Some(slot) = &self.dropped_on {
                *slot.lock().unwrap() = Some(thread::current().id());
            }
        }
    }

    fn probe_graph(probe: Probe) -> Graph {
        Graph::from_effects(vec![Box::new(probe)], STEREO_48K)
    }

    #[test]
    fn without_a_graph_the_audio_passes_through() {
        let (mut runner, _sender) = runner_with(None);
        let mut data: Vec<f32> = (0..2_000).map(|n| (n as f32 * 0.001).sin()).collect();
        let original = data.clone();
        run_all(&mut runner, &mut data);
        assert_eq!(data, original);
        assert!(!runner.is_tripped());
    }

    #[test]
    fn the_initial_graph_processes_from_the_first_sample() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(-6.0206)));
        let mut data = dc(BLOCK_FRAMES, 0.8);
        run_all(&mut runner, &mut data);
        assert!(
            data.iter().all(|s| (s - 0.4).abs() < 1e-4),
            "{:?}",
            &data[..4]
        );
    }

    #[test]
    fn a_graph_for_another_stream_is_not_used_as_the_initial_one() {
        let other = Graph::from_effects(
            vec![Box::new(Preamp::new(-6.0))],
            StreamConfig::new(44_100, 2),
        );
        let (mut runner, _sender) = runner_with(Some(other));
        let mut data = dc(BLOCK_FRAMES, 0.8);
        run_all(&mut runner, &mut data);
        assert!(data.iter().all(|&s| s == 0.8));
    }

    #[test]
    fn a_new_graph_is_crossfaded_without_a_jump() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(0.0)));
        let mut data = dc(BLOCK_FRAMES, 1.0);
        run_all(&mut runner, &mut data);
        assert!(data.iter().all(|&s| (s - 1.0).abs() < 1e-6));

        // Unity gain to -12 dB: from 1.0 to 0.251 over the 960 frames of the fade.
        assert!(sender.send(gain_graph(-12.0)).is_ok());
        let mut data = dc(BLOCK_FRAMES * 4, 1.0);
        run_all(&mut runner, &mut data);

        let left: Vec<f32> = data.iter().step_by(2).copied().collect();
        let target = 10.0_f32.powf(-12.0 / 20.0);
        let step = (1.0 - target) / 960.0;
        for pair in left.windows(2) {
            let jump = pair[0] - pair[1];
            assert!(jump >= -1e-6, "not monotonic: {pair:?}");
            assert!(
                jump <= step * 1.01,
                "jump {jump} is bigger than the slope {step}"
            );
        }
        assert!(
            (left[0] - (1.0 - step)).abs() < 1e-4,
            "starts at {}",
            left[0]
        );
        assert!(
            left[left.len() - 1] - target < 1e-4,
            "ends at {}",
            left[left.len() - 1]
        );
        assert!(left[960..].iter().all(|s| (s - target).abs() < 1e-4));
        // Both channels get the same treatment.
        assert!(data.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]));
    }

    #[test]
    fn after_the_fade_the_old_graph_comes_back_to_be_freed() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(0.0)));
        assert!(sender.send(gain_graph(-6.0)).is_ok());
        let mut data = dc(BLOCK_FRAMES * 3, 1.0);
        run_all(&mut runner, &mut data);

        assert_eq!(runner.stats().swaps, 1);
        assert_eq!(sender.collect_retired(), 1);
        assert_eq!(sender.collect_retired(), 0);
    }

    #[test]
    fn the_old_graph_is_freed_on_the_control_thread() {
        let freed_on = Arc::new(Mutex::new(None));
        let (mut old, _) = probe();
        old.dropped_on = Some(Arc::clone(&freed_on));
        let (mut runner, mut sender) = runner_with(Some(probe_graph(old)));
        assert!(sender.send(gain_graph(0.0)).is_ok());

        let audio_thread = thread::spawn(move || {
            let mut data = dc(BLOCK_FRAMES * 3, 0.5);
            run_all(&mut runner, &mut data);
            runner
        });
        let runner = audio_thread.join().unwrap();
        assert!(freed_on.lock().unwrap().is_none(), "freed too early");

        assert_eq!(sender.collect_retired(), 1);
        assert_eq!(*freed_on.lock().unwrap(), Some(thread::current().id()));
        drop(runner);
    }

    #[test]
    fn a_graph_for_another_stream_is_sent_back_unused() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(0.0)));
        let wrong = Graph::from_effects(
            vec![Box::new(Preamp::new(-20.0))],
            StreamConfig::new(44_100, 2),
        );
        assert!(sender.send(wrong).is_ok());
        let mut data = dc(BLOCK_FRAMES * 3, 1.0);
        run_all(&mut runner, &mut data);

        assert!(
            data.iter().all(|&s| (s - 1.0).abs() < 1e-6),
            "the wrong graph was used"
        );
        assert_eq!(runner.stats().rejected, 1);
        assert_eq!(runner.stats().swaps, 0);
        assert_eq!(sender.collect_retired(), 1);
    }

    #[test]
    fn a_full_queue_gives_the_graph_back() {
        let (_runner, mut sender) = runner_with(None);
        for _ in 0..MESSAGE_SLOTS {
            assert!(sender.send(gain_graph(0.0)).is_ok());
        }
        assert!(sender.send(gain_graph(0.0)).is_err());
    }

    #[test]
    fn several_graphs_in_a_row_end_on_the_last_one() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(0.0)));
        for db in [-6.0206, -12.0412, -18.0618] {
            assert!(sender.send(gain_graph(db)).is_ok());
        }
        let mut data = dc(BLOCK_FRAMES * 12, 1.0);
        run_all(&mut runner, &mut data);

        let last = data[data.len() - 2];
        assert!((last - 0.125).abs() < 1e-3, "ended on {last}");
        assert_eq!(runner.stats().swaps, 3);
        // The first graph and the two in between came back; the last one is still in use.
        assert_eq!(sender.collect_retired(), 3);
    }

    #[test]
    fn nan_output_gives_back_the_input_and_stays_in_bypass() {
        let (mut effect, counters) = probe();
        effect.nan_on_call = Some(3);
        let (mut runner, mut sender) = runner_with(Some(probe_graph(effect)));

        let original = dc(BLOCK_FRAMES * 6, 0.25);
        let mut data = original.clone();
        run_all(&mut runner, &mut data);

        assert_eq!(
            data, original,
            "the NaN block was not replaced by the input"
        );
        assert!(runner.is_tripped());
        assert_eq!(runner.stats().trips, 1);
        assert_eq!(
            counters.calls(),
            3,
            "the effect kept running after the trip"
        );
        assert_eq!(counters.resets(), 1);

        // A new graph ends the bypass, fading in from the unprocessed sound.
        assert!(sender.send(gain_graph(-6.0206)).is_ok());
        let mut data = dc(BLOCK_FRAMES * 4, 0.5);
        run_all(&mut runner, &mut data);
        assert!(!runner.is_tripped());
        let last = data[data.len() - 2];
        assert!((last - 0.25).abs() < 1e-3, "ended on {last}");
        // The stale graph was sent back.
        assert_eq!(sender.collect_retired(), 1);
    }

    #[test]
    fn a_peak_above_the_limit_trips_the_bypass() {
        // +24 dB on 0.5 is about 7.9, above the limit of 4.0.
        let (mut runner, _sender) = runner_with(Some(gain_graph(24.0)));
        let original = dc(BLOCK_FRAMES, 0.5);
        let mut data = original.clone();
        run_all(&mut runner, &mut data);
        assert_eq!(data, original);
        assert!(runner.is_tripped());

        // +24 dB on 0.1 is 1.6: loud, but under the limit, and so is allowed.
        let (mut runner, _sender) = runner_with(Some(gain_graph(24.0)));
        let mut data = dc(BLOCK_FRAMES, 0.1);
        run_all(&mut runner, &mut data);
        assert!(!runner.is_tripped());
        assert!((data[0] - 1.585).abs() < 0.01);
    }

    #[test]
    fn input_that_is_not_a_signal_goes_through_without_touching_the_effects() {
        let (effect, counters) = probe();
        let (mut runner, _sender) = runner_with(Some(probe_graph(effect)));

        let mut bad = dc(BLOCK_FRAMES, 0.1);
        bad[10] = f32::NAN;
        bad[11] = f32::INFINITY;
        let before: Vec<u32> = bad.iter().map(|s| s.to_bits()).collect();
        run_all(&mut runner, &mut bad);
        let after: Vec<u32> = bad.iter().map(|s| s.to_bits()).collect();
        assert_eq!(before, after);
        assert_eq!(counters.calls(), 0);
        assert!(!runner.is_tripped());
        assert_eq!(runner.stats().bad_input, 1);

        let mut good = dc(BLOCK_FRAMES, 0.1);
        run_all(&mut runner, &mut good);
        assert_eq!(counters.calls(), 1);
    }

    #[test]
    fn silence_is_skipped_after_two_quiet_blocks_and_sound_wakes_it_up() {
        let (effect, counters) = probe();
        let (mut runner, _sender) = runner_with(Some(probe_graph(effect)));

        run_all(&mut runner, &mut dc(BLOCK_FRAMES, 0.3));
        assert_eq!(counters.calls(), 1);

        run_all(&mut runner, &mut dc(BLOCK_FRAMES * 10, 0.0));
        assert_eq!(
            counters.calls(),
            3,
            "two silent blocks are processed, the rest skipped"
        );
        assert_eq!(counters.resets(), 1);
        assert_eq!(runner.stats().skipped_silent, 8);

        run_all(&mut runner, &mut dc(BLOCK_FRAMES, 0.3));
        assert_eq!(counters.calls(), 4);
        // Sound ends the skipping, so silence has to be recognised again.
        run_all(&mut runner, &mut dc(BLOCK_FRAMES * 4, 0.0));
        assert_eq!(counters.calls(), 6);
    }

    #[test]
    fn a_ringing_tail_is_never_cut_off() {
        let eq = || {
            Graph::from_effects(
                vec![Box::new(ParametricEq::new(vec![EqBand::peaking(
                    100.0, 12.0, 10.0,
                )]))],
                STEREO_48K,
            )
        };
        let mut input = dc(BLOCK_FRAMES * 120, 0.0);
        input[0] = 0.5;
        input[1] = 0.5;

        let mut expected = input.clone();
        let mut plain = eq();
        for block in expected.chunks_mut(BLOCK_FRAMES * 2) {
            plain.process(&mut AudioBuffer::new(block, 2).unwrap());
        }

        let (mut runner, _sender) = runner_with(Some(eq()));
        let mut data = input;
        run_all(&mut runner, &mut data);

        assert!(runner.stats().skipped_silent > 0, "the tail never died out");
        for (got, want) in data.iter().zip(&expected) {
            assert!((got - want).abs() < 2e-6, "{got} vs {want}");
        }
        // The tail really did ring for many blocks before the skipping started.
        assert!(
            expected[BLOCK_FRAMES * 2 * 20..][..2]
                .iter()
                .any(|s| s.abs() > SILENCE_PEAK)
        );
    }

    #[test]
    fn a_long_block_is_processed_in_pieces() {
        let (mut runner, _sender) = Runner::new(STEREO_48K, 100, Some(gain_graph(-6.0206)));
        let mut data = dc(1_000, 0.8);
        runner.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        assert!(data.iter().all(|s| (s - 0.4).abs() < 1e-4));
        assert_eq!(runner.stats().blocks, 10);
    }

    #[test]
    fn a_buffer_with_another_channel_count_is_left_alone() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(-20.0)));
        let mut data = vec![0.5_f32; 600];
        runner.process(&mut AudioBuffer::new(&mut data, 3).unwrap());
        assert!(data.iter().all(|&s| s == 0.5));
    }

    #[test]
    fn the_latency_is_the_one_of_the_graph_in_use() {
        let (runner, _sender) = runner_with(None);
        assert_eq!(runner.latency_samples(), 0);
        let (mut effect, _) = probe();
        effect.latency = 7;
        let (runner, _sender) = runner_with(Some(probe_graph(effect)));
        assert_eq!(runner.latency_samples(), 7);
    }

    // --- prepared parameter changes (D-47) ---

    fn change(db: f32) -> Change {
        Change {
            node: 0,
            change: ParamChange::preamp(db),
        }
    }

    fn left_of(data: &[f32]) -> Vec<f32> {
        data.iter().step_by(2).copied().collect()
    }

    #[test]
    fn a_change_moves_the_running_graph_with_a_glide_and_no_fade() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(0.0)));
        sender.send_change(change(-6.0206)).unwrap();
        let mut data = dc(BLOCK_FRAMES * 4, 1.0);
        run_all(&mut runner, &mut data);

        let left = left_of(&data);
        assert!(left[0] > 0.9, "no jump: {}", left[0]);
        assert!((left[left.len() - 1] - 0.5).abs() < 1e-3);
        // The glide takes 10 ms (480 frames) from 1.0 to 0.5.
        let biggest_step = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(biggest_step <= 0.5 / 480.0 * 1.1, "{biggest_step}");
        let stats = runner.stats();
        assert_eq!((stats.swaps, stats.changes), (0, 1));
    }

    #[test]
    fn a_change_sent_after_a_graph_belongs_to_that_graph() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(-20.0)));
        sender.send(gain_graph(0.0)).unwrap();
        sender.send_change(change(-6.0206)).unwrap();
        let mut data = dc(BLOCK_FRAMES * 10, 1.0);
        run_all(&mut runner, &mut data);
        let left = left_of(&data);
        assert!((left[left.len() - 1] - 0.5).abs() < 1e-3);
    }

    #[test]
    fn changes_queued_behind_a_second_graph_wait_for_it() {
        let (mut runner, mut sender) = runner_with(Some(gain_graph(-20.0)));
        sender.send(gain_graph(-10.0)).unwrap();
        sender.send(gain_graph(0.0)).unwrap();
        sender.send_change(change(-6.0206)).unwrap();
        let mut data = dc(BLOCK_FRAMES * 20, 1.0);
        run_all(&mut runner, &mut data);
        let left = left_of(&data);
        assert!((left[left.len() - 1] - 0.5).abs() < 1e-3);
        let stats = runner.stats();
        assert_eq!((stats.swaps, stats.changes, stats.leaked), (2, 1, 0));
    }

    #[test]
    fn a_change_with_no_graph_is_dropped() {
        let (mut runner, mut sender) = runner_with(None);
        sender.send_change(change(-20.0)).unwrap();
        let mut data = dc(BLOCK_FRAMES, 0.7);
        run_all(&mut runner, &mut data);
        assert!(data.iter().all(|&s| s == 0.7));
        assert_eq!(runner.stats().changes, 0);
    }

    #[test]
    fn a_full_queue_gives_the_change_back() {
        let (_runner, mut sender) = runner_with(None);
        for _ in 0..MESSAGE_SLOTS {
            assert!(sender.send_change(change(-1.0)).is_ok());
        }
        assert_eq!(sender.send_change(change(-2.0)), Err(change(-2.0)));
    }

    // --- levels for the meters ---

    #[test]
    fn the_spectrum_tap_gets_the_input_and_the_output_only_while_wanted() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(-6.0206)));
        let (writer, mut reader) = crate::spectrum_tap();
        runner.set_spectrum_tap(writer);
        let block: Vec<f32> = (0..BLOCK_FRAMES).flat_map(|_| [0.5, 0.5]).collect();

        // Nobody asked: nothing is copied.
        run_all(&mut runner, &mut block.clone());
        reader.drain();
        assert_eq!(reader.filled(), 0);

        reader.set_wanted(true);
        run_all(&mut runner, &mut block.clone());
        reader.drain();
        assert_eq!(reader.filled(), BLOCK_FRAMES);
        let n = sfx_dsp::spectrum::FFT_SIZE;
        let (mut input, mut output) = (vec![0.0; n], vec![0.0; n]);
        reader.copy_windows(&mut input, &mut output);
        assert!((input[n - 1] - 0.5).abs() < 1e-6);
        // The preamp halves it.
        assert!((output[n - 1] - 0.25).abs() < 1e-3);
    }

    #[test]
    fn the_cost_tap_times_blocks_and_stages_only_while_wanted() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(-6.0206)));
        let (writer, mut reader) = crate::cost_tap();
        runner.set_cost_tap(writer);
        let block: Vec<f32> = (0..BLOCK_FRAMES).flat_map(|_| [0.5, 0.5]).collect();

        // Nobody asked: nothing is timed.
        run_all(&mut runner, &mut block.clone());
        assert_eq!(reader.take().blocks, 0);

        reader.set_wanted(true);
        run_all(&mut runner, &mut block.clone());
        run_all(&mut runner, &mut block.clone());
        let sample = reader.take();
        assert_eq!(sample.blocks, 2);
        assert_eq!(sample.frames, 2 * BLOCK_FRAMES as u64);
        assert!(sample.worst_ns <= sample.total_ns && sample.total_ns > 0);
        assert_eq!(sample.stages.len(), 1, "one preamp");
        assert!(sample.stages[0].ns <= sample.total_ns);
        assert_eq!(sample.latency_frames(), 0);
    }

    #[test]
    fn levels_hold_the_peak_and_rms_of_every_channel_before_and_after_the_graph() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(-6.0206)));
        let mut data: Vec<f32> = (0..BLOCK_FRAMES).flat_map(|_| [0.5, -0.25]).collect();
        run_all(&mut runner, &mut data);
        let levels = runner.levels();
        // Constant signals: the peak and the rms are the absolute value.
        assert!((levels.in_peak[0] - 0.5).abs() < 1e-6);
        assert!((levels.in_peak[1] - 0.25).abs() < 1e-6);
        assert!((levels.in_rms[0] - 0.5).abs() < 1e-5);
        assert!((levels.in_rms[1] - 0.25).abs() < 1e-5);
        // The preamp (-6 dB, already settled at the first sample) halves them.
        assert!((levels.out_peak[0] - 0.25).abs() < 1e-3);
        assert!((levels.out_rms[1] - 0.125).abs() < 1e-3);
        // Channels the stream does not have stay at zero.
        assert_eq!(levels.in_peak[2], 0.0);
    }

    #[test]
    fn silence_has_zero_levels_and_a_block_without_a_graph_passes_its_level_through() {
        let (mut runner, _sender) = runner_with(None);
        let mut data = dc(BLOCK_FRAMES, 0.0);
        run_all(&mut runner, &mut data);
        assert_eq!(runner.levels().in_peak[0], 0.0);
        assert_eq!(runner.levels().out_rms[0], 0.0);

        let mut data = dc(BLOCK_FRAMES, 0.4);
        run_all(&mut runner, &mut data);
        assert!((runner.levels().out_peak[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn skipped_silence_has_zero_levels_and_sound_brings_them_back() {
        let (mut runner, _sender) = runner_with(Some(gain_graph(0.0)));
        let mut loud = dc(BLOCK_FRAMES, 0.5);
        run_all(&mut runner, &mut loud);
        assert!(runner.levels().in_peak[0] > 0.4);

        let mut quiet = dc(BLOCK_FRAMES * 4, 0.0);
        run_all(&mut runner, &mut quiet);
        assert!(runner.stats().skipped_silent > 0, "silence was skipped");
        assert_eq!(*runner.levels(), Levels::default());

        let mut loud = dc(BLOCK_FRAMES, 0.25);
        run_all(&mut runner, &mut loud);
        assert!((runner.levels().out_peak[0] - 0.25).abs() < 1e-6);
    }
}
