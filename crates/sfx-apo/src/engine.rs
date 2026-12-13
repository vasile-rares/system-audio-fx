//! The engine inside the APO: the config file, a background thread that watches it, and the
//! `sfx_engine::Runner` that applies the result (D-35, D-38).
//!
//! `EngineEffect` is an `Effect`, so `Processor` (the panic boundary) runs it like any other.
//! `prepare` (called from `LockForProcess`) reads the config and starts the watcher; `process`
//! only hands the block to the `Runner`; `release` (called from `UnlockForProcess`) stops the
//! thread. Everything slow (reading, parsing, compiling, freeing old graphs) happens on the
//! watcher thread or in `prepare`, never in `process`.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use sfx_engine::{
    AudioBuffer, Config, Effect, Graph, GraphSender, ParamInfo, Runner, StreamConfig,
};

use crate::log;

/// How often the watcher looks at the config file (about the longest delay of a reload).
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// The runner takes longer host blocks in pieces of at most this many frames (about 85 ms at
/// 48 kHz), so its buffers are small and fixed whatever Windows promises.
const MAX_BLOCK_FRAMES: usize = 4096;

/// What changed on the file, as far as we can tell without reading it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn stamp(path: &std::path::Path) -> Option<Stamp> {
    let meta = fs::metadata(path).ok()?;
    Some(Stamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

/// Reads the config file and builds a graph for one stream format, when it is new.
struct ConfigReloader {
    path: PathBuf,
    stream: StreamConfig,
    /// The file as it was when it was last read; `None` while there is no file.
    last: Option<Stamp>,
}

impl ConfigReloader {
    fn new(path: PathBuf, stream: StreamConfig) -> Self {
        Self {
            path,
            stream,
            last: None,
        }
    }

    /// The graph for the file as it is now. `None` when there is no usable file: the audio
    /// then passes unchanged (D-35).
    fn load_initial(&mut self) -> Option<Graph> {
        self.last = stamp(&self.path);
        if self.last.is_none() {
            log::info(&format!(
                "no config file at {}: the audio passes unchanged until one is written",
                self.path.display()
            ));
            return None;
        }
        self.load()
    }

    /// A new graph when the file has changed since the last look. A file that cannot be used
    /// (broken, unreadable, removed) gives `None` and the last good graph keeps running.
    fn poll(&mut self) -> Option<Graph> {
        let now = stamp(&self.path);
        if now == self.last {
            return None;
        }
        let removed = now.is_none();
        self.last = now;
        if removed {
            log::warn("the config file was removed: keeping the last graph");
            return None;
        }
        self.load()
    }

    /// Makes the next `poll` read the file again (used when a graph could not be delivered).
    fn forget(&mut self) {
        self.last = None;
    }

    fn load(&self) -> Option<Graph> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) => {
                log::error(&format!("cannot read {}: {error}", self.path.display()));
                return None;
            }
        };
        let config = match Config::parse(&text) {
            Ok(config) => config,
            Err(error) => {
                log::error(&format!(
                    "{} is not usable, keeping the last graph: {error}",
                    self.path.display()
                ));
                return None;
            }
        };
        let compiled = config.compile(self.stream);
        for warning in &compiled.warnings {
            log::warn(&format!("config: {warning}"));
        }
        log::info(&format!(
            "config loaded for {} Hz, {} ch: {}",
            self.stream.sample_rate, self.stream.channels, compiled.summary
        ));
        Some(compiled.graph)
    }
}

/// A thread that polls the config file and hands new graphs to the runner. Dropping it stops
/// the thread at once and waits for it, so no thread outlives the APO (and the DLL).
struct Watcher {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    fn start(
        mut reloader: ConfigReloader,
        mut sender: GraphSender,
        interval: Duration,
    ) -> io::Result<Self> {
        let (stop, wake) = mpsc::channel::<()>();
        let thread = thread::Builder::new()
            .name("sfx-config-watcher".to_string())
            .spawn(move || {
                // `recv_timeout` is both the sleep and the stop signal: a timeout means "look
                // at the file", a disconnected channel (the sender dropped) means "stop".
                while let Err(mpsc::RecvTimeoutError::Timeout) = wake.recv_timeout(interval) {
                    sender.collect_retired();
                    if let Some(graph) = reloader.poll()
                        && sender.send(graph).is_err()
                    {
                        log::warn("the audio thread is not taking graphs; will try again");
                        reloader.forget();
                    }
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            log::error("the config watcher thread panicked");
        }
    }
}

/// The effect the APO runs: whatever the config file says, applied through a `Runner`.
pub struct EngineEffect {
    path: PathBuf,
    interval: Duration,
    runner: Option<Runner>,
    watcher: Option<Watcher>,
}

impl std::fmt::Debug for EngineEffect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineEffect")
            .field("path", &self.path)
            .field("running", &self.runner.is_some())
            .finish_non_exhaustive()
    }
}

impl EngineEffect {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            interval: POLL_INTERVAL,
            runner: None,
            watcher: None,
        }
    }

    /// Looks at the file this often instead of every 500 ms (for tests).
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }
}

impl Effect for EngineEffect {
    fn prepare(&mut self, config: StreamConfig) {
        self.release();
        let mut reloader = ConfigReloader::new(self.path.clone(), config);
        let initial = reloader.load_initial();
        let (runner, sender) = Runner::new(config, MAX_BLOCK_FRAMES, initial);
        self.watcher = match Watcher::start(reloader, sender, self.interval) {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                log::error(&format!("cannot start the config watcher: {error}"));
                None
            }
        };
        self.runner = Some(runner);
    }

    fn release(&mut self) {
        self.watcher = None;
        if let Some(runner) = self.runner.take() {
            log::info(&format!("stream stopped: {:?}", runner.stats()));
        }
    }

    fn params(&self) -> Vec<ParamInfo> {
        Vec::new()
    }

    fn set_param(&mut self, _index: usize, _value: f32) {}

    fn latency_samples(&self) -> usize {
        self.runner.as_ref().map_or(0, Runner::latency_samples)
    }

    fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        if let Some(runner) = self.runner.as_mut() {
            runner.process(buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::time::Instant;

    const STEREO_48K: StreamConfig = StreamConfig {
        sample_rate: 48_000,
        channels: 2,
    };
    const FAST: Duration = Duration::from_millis(10);
    const BLOCK_FRAMES: usize = 480;
    /// 0.5 as a gain, in dB.
    const MINUS_6_DB: &str = "-6.0206";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir()
                .join("sfx-apo-engine-tests")
                .join(format!("{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn config(&self) -> PathBuf {
            self.0.join("config.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn gain_config(gain_db: &str) -> String {
        format!(
            r#"{{ "version": 1, "headroom": "off", "chain": [ {{ "type": "preamp", "gain_db": {gain_db} }} ] }}"#
        )
    }

    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
    }

    fn prepared(path: PathBuf) -> EngineEffect {
        let mut effect = EngineEffect::new(path).with_poll_interval(FAST);
        effect.prepare(STEREO_48K);
        effect
    }

    /// Runs one block of constant `level` and returns the left channel.
    fn block(effect: &mut EngineEffect, level: f32) -> Vec<f32> {
        let mut data = vec![level; BLOCK_FRAMES * 2];
        effect.process(&mut AudioBuffer::new(&mut data, 2).unwrap());
        data.iter().step_by(2).copied().collect()
    }

    /// Runs blocks of 1.0 until the output settles near `target`, and returns everything the
    /// left channel produced on the way. Fails after five seconds.
    fn run_until(effect: &mut EngineEffect, target: f32) -> Vec<f32> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut heard = Vec::new();
        loop {
            let out = block(effect, 1.0);
            heard.extend(&out);
            if (out[out.len() - 1] - target).abs() < 1e-4 {
                return heard;
            }
            assert!(
                Instant::now() < deadline,
                "never reached {target}: {:?}",
                &out[..4]
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn without_a_config_file_the_audio_passes_unchanged() {
        let dir = TempDir::new("missing");
        let mut effect = prepared(dir.config());
        assert!(block(&mut effect, 0.7).iter().all(|&s| s == 0.7));
        assert_eq!(effect.latency_samples(), 0);
    }

    #[test]
    fn the_config_applies_from_the_first_block() {
        let dir = TempDir::new("first");
        write(&dir.config(), &gain_config(MINUS_6_DB));
        let mut effect = prepared(dir.config());
        assert!(
            block(&mut effect, 1.0)
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-4)
        );
    }

    #[test]
    fn editing_the_file_changes_the_sound_without_a_jump() {
        let dir = TempDir::new("edit");
        write(&dir.config(), &gain_config("-12"));
        let mut effect = prepared(dir.config());
        let settled = block(&mut effect, 1.0);
        let before = settled[settled.len() - 1];
        assert!((before - 0.251_19).abs() < 1e-3, "{before}");

        write(&dir.config(), &gain_config(MINUS_6_DB));
        let heard = run_until(&mut effect, 0.5);

        // From 0.251 to 0.5 over the 20 ms fade (960 frames): the steepest step is the slope.
        let slope = (0.5 - before) / 960.0;
        let biggest_step = heard
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            biggest_step <= slope * 1.05,
            "step {biggest_step} against slope {slope}"
        );
        assert!(
            heard.windows(2).all(|pair| pair[1] >= pair[0] - 1e-6),
            "not monotonic"
        );
    }

    #[test]
    fn a_broken_edit_keeps_the_last_good_graph_and_a_fixed_one_is_picked_up() {
        let dir = TempDir::new("broken");
        write(&dir.config(), &gain_config("-12"));
        let mut effect = prepared(dir.config());

        write(
            &dir.config(),
            r#"{ "version": 1, "chain": [ { "type": "reverb" } ] }"#,
        );
        thread::sleep(FAST * 10);
        let out = block(&mut effect, 1.0);
        assert!(
            out.iter().all(|s| (s - 0.251_19).abs() < 1e-3),
            "{:?}",
            &out[..4]
        );

        write(&dir.config(), &gain_config(MINUS_6_DB));
        run_until(&mut effect, 0.5);
    }

    #[test]
    fn a_config_written_later_is_picked_up() {
        let dir = TempDir::new("later");
        let mut effect = prepared(dir.config());
        assert!(block(&mut effect, 1.0).iter().all(|&s| s == 1.0));

        write(&dir.config(), &gain_config(MINUS_6_DB));
        run_until(&mut effect, 0.5);
    }

    #[test]
    fn removing_the_file_keeps_the_last_graph() {
        let dir = TempDir::new("removed");
        write(&dir.config(), &gain_config(MINUS_6_DB));
        let mut effect = prepared(dir.config());
        fs::remove_file(dir.config()).unwrap();
        thread::sleep(FAST * 10);
        assert!(
            block(&mut effect, 1.0)
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-4)
        );
    }

    #[test]
    fn release_stops_the_watcher_and_prepare_starts_it_again() {
        let dir = TempDir::new("release");
        write(&dir.config(), &gain_config("-12"));
        let mut effect = prepared(dir.config());
        assert!(effect.watcher.is_some());

        effect.release();
        assert!(effect.watcher.is_none());
        assert!(effect.runner.is_none());
        assert!(
            block(&mut effect, 0.7).iter().all(|&s| s == 0.7),
            "no runner, no change"
        );

        write(&dir.config(), &gain_config(MINUS_6_DB));
        effect.prepare(STEREO_48K);
        assert!(effect.watcher.is_some());
        assert!(
            block(&mut effect, 1.0)
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-4)
        );
    }

    #[test]
    fn dropping_the_effect_stops_the_thread_without_waiting_for_the_poll() {
        let dir = TempDir::new("drop");
        let mut effect =
            EngineEffect::new(dir.config()).with_poll_interval(Duration::from_secs(60));
        effect.prepare(STEREO_48K);
        let started = Instant::now();
        drop(effect);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited for the poll"
        );
    }

    #[test]
    fn the_reloader_only_loads_a_file_that_changed() {
        let dir = TempDir::new("reloader");
        write(&dir.config(), &gain_config("-12"));
        let mut reloader = ConfigReloader::new(dir.config(), STEREO_48K);
        assert!(reloader.load_initial().is_some());
        assert!(reloader.poll().is_none(), "nothing changed");

        write(&dir.config(), &gain_config(MINUS_6_DB));
        assert!(reloader.poll().is_some());
        assert!(reloader.poll().is_none());

        reloader.forget();
        assert!(reloader.poll().is_some(), "forgotten, so read again");
    }

    #[test]
    fn the_reloader_gives_nothing_for_a_broken_or_removed_file() {
        let dir = TempDir::new("reloader-bad");
        write(&dir.config(), &gain_config("-12"));
        let mut reloader = ConfigReloader::new(dir.config(), STEREO_48K);
        assert!(reloader.load_initial().is_some());

        write(&dir.config(), "this is not json at all");
        assert!(reloader.poll().is_none());
        assert!(
            reloader.poll().is_none(),
            "a bad file is not read over and over"
        );

        fs::remove_file(dir.config()).unwrap();
        assert!(reloader.poll().is_none());

        write(&dir.config(), &gain_config("-12"));
        assert!(
            reloader.poll().is_some(),
            "a new file after removal is loaded"
        );
    }
}
