//! The engine inside the APO: the config file, the live values from the tray, a background
//! thread that follows both, and the `sfx_engine::Runner` that applies the result (D-35, D-38,
//! D-47).
//!
//! `EngineEffect` is an `Effect`, so `Processor` (the panic boundary) runs it like any other.
//! `prepare` (called from `LockForProcess`) reads the config and starts the control thread;
//! `process` only hands the block to the `Runner` and publishes its levels; `release` (called
//! from `UnlockForProcess`) stops the thread. Everything slow (reading, parsing, compiling,
//! working out what a live value changes, freeing old graphs) happens on the control thread or
//! in `prepare`, never in `process`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use sfx_engine::{
    AudioBuffer, Config, Controller, Effect, Graph, GraphSender, ParamInfo, Runner, StreamConfig,
    Update,
};
use sfx_ipc::layout::key_hash;

use crate::live::{LiveLink, Publisher};
use crate::log;
use crate::paths::EndpointFiles;

/// How often the control thread looks at the config file (about the longest delay of a reload).
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// How often the control thread looks at the shared memory: the live values glide over 10 ms
/// (D-47). Windows rounds the wait up to its 15.6 ms timer tick, so in practice about 64 times
/// a second (D-53).
pub const LIVE_INTERVAL: Duration = Duration::from_millis(10);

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

/// A config file as it was when it was last looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    path: PathBuf,
    stamp: Stamp,
}

/// Reads the config file when it is new. With several candidate files the first that exists is
/// the config, so a file that appears or disappears also changes which one is read (D-49).
struct ConfigReloader {
    /// Most specific first: `config\<endpoint-id>.json`, then `config.json`.
    paths: Vec<PathBuf>,
    /// The file that was last read; `None` while none of the candidates exists.
    last: Option<Seen>,
}

impl ConfigReloader {
    #[cfg(test)]
    fn new(path: PathBuf) -> Self {
        Self::with_candidates(vec![path])
    }

    fn with_candidates(paths: Vec<PathBuf>) -> Self {
        Self { paths, last: None }
    }

    /// The first candidate that exists, with its stamp.
    fn locate(&self) -> Option<Seen> {
        self.paths.iter().find_map(|path| {
            stamp(path).map(|stamp| Seen {
                path: path.clone(),
                stamp,
            })
        })
    }

    /// The config in the file as it is now. `None` when there is no usable file: the audio
    /// then passes unchanged (D-35).
    fn load_initial(&mut self) -> Option<Config> {
        self.last = self.locate();
        let Some(seen) = &self.last else {
            let wanted: Vec<_> = self.paths.iter().map(|p| p.display().to_string()).collect();
            log::info(&format!(
                "no config file ({}): the audio passes unchanged until one is written",
                wanted.join(" or ")
            ));
            return None;
        };
        log::info(&format!("config file: {}", seen.path.display()));
        self.load(&seen.path)
    }

    /// A new config when the file has changed since the last look, or when another candidate
    /// has become the first that exists. A file that cannot be used (broken, unreadable, none
    /// left) gives `None` and the last good graph keeps running.
    fn poll(&mut self) -> Option<Config> {
        let now = self.locate();
        if now == self.last {
            return None;
        }
        let previous = std::mem::replace(&mut self.last, now.clone());
        let Some(seen) = now else {
            log::warn("the config file was removed: keeping the last graph");
            return None;
        };
        if previous.is_some_and(|before| before.path != seen.path) {
            log::info(&format!("config file is now {}", seen.path.display()));
        }
        self.load(&seen.path)
    }

    /// Makes the next `poll` read the file again (used when a graph could not be delivered).
    fn forget(&mut self) {
        self.last = None;
    }

    fn load(&self, path: &Path) -> Option<Config> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                log::error(&format!("cannot read {}: {error}", path.display()));
                return None;
            }
        };
        match Config::parse(&text) {
            Ok(config) => Some(config),
            Err(error) => {
                log::error(&format!(
                    "{} is not usable, keeping the last graph: {error}",
                    path.display()
                ));
                None
            }
        }
    }
}

/// Everything the control thread works with: the file, the live values, the queue to the audio
/// thread. Its methods do one look each, so tests can drive them without a thread.
struct ControlLoop {
    reloader: ConfigReloader,
    controller: Controller,
    sender: GraphSender,
    live: Option<LiveLink>,
    /// The key of each parameter path in the shared table (`key_hash` of the path).
    keys: HashMap<u32, String>,
}

/// Gives the controller a new config and returns the graph to run, logging what the compiler
/// had to say.
fn adopt(controller: &mut Controller, config: Config) -> Graph {
    let compiled = controller.set_base(config);
    for warning in &compiled.warnings {
        log::warn(&format!("config: {warning}"));
    }
    let stream = compiled.graph.stream();
    log::info(&format!(
        "config loaded for {} Hz, {} ch: {}",
        stream.sample_rate, stream.channels, compiled.summary
    ));
    compiled.graph
}

impl ControlLoop {
    fn rebuild_keys(&mut self) {
        self.keys.clear();
        for path in self.controller.paths() {
            let key = key_hash(&path);
            match self.keys.get(&key) {
                Some(other) => log::warn(&format!(
                    "live parameters {other} and {path} have the same key; {path} cannot be \
                     changed live"
                )),
                None => {
                    self.keys.insert(key, path);
                }
            }
        }
    }

    /// One look at the shared memory: heartbeat, new live values, a new generation.
    fn live_tick(&mut self) {
        let Some(live) = self.live.as_mut() else {
            return;
        };
        let mut moved = Vec::new();
        let renewed = live.tick(|key, value| moved.push((key, value)));
        if renewed {
            log::info("the tray saved its changes: the live values are dropped");
            self.controller.drop_overlay();
            // The tray writes the file before it raises the generation, so the new file is
            // there. Read it now: left to the slower file look, the sound would go back to the
            // old file for a moment, and then to the new one.
            self.file_tick();
        }
        for (key, value) in moved {
            match self.keys.get(&key) {
                Some(path) => {
                    self.controller.set_live(path, value);
                }
                None => log::debug(&format!("no live parameter has the key {key:#010x}")),
            }
        }
        self.deliver();
    }

    /// Sends the audio thread what the live values changed.
    fn deliver(&mut self) {
        match self.controller.update() {
            Update::Nothing => {}
            Update::Changes(changes) => {
                for change in changes {
                    if self.sender.send_change(change).is_err() {
                        log::warn("the audio thread is not taking changes; sending a whole graph");
                        self.controller.resync();
                        break;
                    }
                }
            }
            Update::Rebuild(compiled) => {
                log::info(&format!("live change of structure: {}", compiled.summary));
                if self.sender.send(compiled.graph).is_err() {
                    log::warn("the audio thread is not taking graphs; will try again");
                    self.controller.resync();
                }
            }
        }
    }

    /// One look at the config file.
    fn file_tick(&mut self) {
        self.sender.collect_retired();
        if let Some(config) = self.reloader.poll() {
            let graph = adopt(&mut self.controller, config);
            self.rebuild_keys();
            if self.sender.send(graph).is_err() {
                log::warn("the audio thread is not taking graphs; will try again");
                self.reloader.forget();
            }
        }
    }
}

/// A thread that runs a `ControlLoop`. Dropping it stops the thread at once and waits for it,
/// so no thread outlives the APO (and the DLL).
struct Watcher {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    fn start(mut control: ControlLoop, interval: Duration) -> io::Result<Self> {
        let (stop, wake) = mpsc::channel::<()>();
        // With shared memory the thread wakes often for it; the file is still looked at only
        // every `interval`.
        let tick = if control.live.is_some() {
            interval.min(LIVE_INTERVAL)
        } else {
            interval
        };
        let thread = thread::Builder::new()
            .name("sfx-control".to_string())
            .spawn(move || {
                let mut last_file_check = Instant::now();
                // `recv_timeout` is both the sleep and the stop signal: a timeout means "look",
                // a disconnected channel (the sender dropped) means "stop".
                while let Err(mpsc::RecvTimeoutError::Timeout) = wake.recv_timeout(tick) {
                    control.live_tick();
                    if last_file_check.elapsed() >= interval {
                        last_file_check = Instant::now();
                        control.file_tick();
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
            log::error("the control thread panicked");
        }
    }
}

/// The effect the APO runs: whatever the config file and the live values say, applied through
/// a `Runner`.
pub struct EngineEffect {
    path: PathBuf,
    /// The shared memory file shared with the tray; none means no live values.
    live_path: Option<PathBuf>,
    /// The file names of one endpoint, known only after `Initialize`; when set, it decides the
    /// config and shared files at `prepare` instead of `path` and `live_path`.
    files: Option<Arc<EndpointFiles>>,
    interval: Duration,
    runner: Option<Runner>,
    /// Where the audio thread writes levels and counters.
    publisher: Option<Publisher>,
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
            live_path: None,
            files: None,
            interval: POLL_INTERVAL,
            runner: None,
            publisher: None,
            watcher: None,
        }
    }

    /// Shares the stream's status and receives live values through this memory-mapped file
    /// (D-46). Without it the engine only follows the config file.
    #[must_use]
    pub fn with_live_file(mut self, path: PathBuf) -> Self {
        self.live_path = Some(path);
        self
    }

    /// Takes the config and shared file names from `files` each time the stream starts, so an
    /// endpoint learned in `Initialize` is used (D-49).
    #[must_use]
    pub fn with_files(mut self, files: Arc<EndpointFiles>) -> Self {
        self.files = Some(files);
        self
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
        let (candidates, live_path) = match &self.files {
            Some(files) => (files.config_paths(), Some(files.live_path())),
            None => (vec![self.path.clone()], self.live_path.clone()),
        };
        let mut live = live_path
            .as_deref()
            .and_then(|path| LiveLink::open(path, config));
        self.publisher = live.as_ref().map(LiveLink::publisher);

        let mut reloader = ConfigReloader::with_candidates(candidates);
        let mut controller = Controller::new(config);
        let initial = reloader
            .load_initial()
            .map(|file| adopt(&mut controller, file));
        let (mut runner, sender) = Runner::new(config, MAX_BLOCK_FRAMES, initial);
        if let Some(tap) = live.as_mut().and_then(LiveLink::take_spectrum_tap) {
            runner.set_spectrum_tap(tap);
        }
        if let Some(tap) = live.as_mut().and_then(LiveLink::take_cost_tap) {
            runner.set_cost_tap(tap);
        }
        let mut control = ControlLoop {
            reloader,
            controller,
            sender,
            live,
            keys: HashMap::new(),
        };
        control.rebuild_keys();
        self.watcher = match Watcher::start(control, self.interval) {
            Ok(watcher) => Some(watcher),
            Err(error) => {
                log::error(&format!("cannot start the control thread: {error}"));
                None
            }
        };
        self.runner = Some(runner);
    }

    fn release(&mut self) {
        // The publisher first: after this nothing writes the shared memory but the thread
        // that is about to stop.
        self.publisher = None;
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

    fn on_fault(&mut self) {
        if let Some(publisher) = &self.publisher {
            publisher.mark_faulted();
        }
    }

    fn process(&mut self, buf: &mut AudioBuffer<'_>) {
        if let Some(runner) = self.runner.as_mut() {
            runner.process(buf);
            if let Some(publisher) = &self.publisher {
                publisher.publish(runner.levels(), &runner.stats(), runner.is_tripped());
            }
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
        let mut reloader = ConfigReloader::new(dir.config());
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
        let mut reloader = ConfigReloader::new(dir.config());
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

    // --- a file per endpoint (M4 step 4) ---

    fn endpoint_file(dir: &TempDir) -> PathBuf {
        dir.0.join("endpoint.json")
    }

    fn parsed(gain_db: &str) -> Config {
        Config::parse(&gain_config(gain_db)).unwrap()
    }

    fn endpoint_reloader(dir: &TempDir) -> ConfigReloader {
        ConfigReloader::with_candidates(vec![endpoint_file(dir), dir.config()])
    }

    #[test]
    fn the_endpoint_file_is_read_before_the_default() {
        let dir = TempDir::new("endpoint-first");
        write(&dir.config(), &gain_config("-12"));
        write(&endpoint_file(&dir), &gain_config(MINUS_6_DB));
        let mut reloader = endpoint_reloader(&dir);
        assert_eq!(reloader.load_initial(), Some(parsed(MINUS_6_DB)));
        assert!(reloader.poll().is_none(), "nothing changed");

        write(&dir.config(), &gain_config("-3"));
        assert!(
            reloader.poll().is_none(),
            "the default is not looked at while the endpoint has a file"
        );
    }

    #[test]
    fn without_an_endpoint_file_the_default_is_read() {
        let dir = TempDir::new("endpoint-default");
        write(&dir.config(), &gain_config("-12"));
        let mut reloader = endpoint_reloader(&dir);
        assert_eq!(reloader.load_initial(), Some(parsed("-12")));

        write(&dir.config(), &gain_config("-3"));
        assert_eq!(reloader.poll(), Some(parsed("-3")));
    }

    #[test]
    fn an_endpoint_file_that_appears_takes_over_and_one_that_goes_gives_the_default_back() {
        let dir = TempDir::new("endpoint-switch");
        write(&dir.config(), &gain_config("-12"));
        let mut reloader = endpoint_reloader(&dir);
        assert!(reloader.load_initial().is_some());

        write(&endpoint_file(&dir), &gain_config(MINUS_6_DB));
        assert_eq!(reloader.poll(), Some(parsed(MINUS_6_DB)));
        assert!(reloader.poll().is_none());

        fs::remove_file(endpoint_file(&dir)).unwrap();
        assert_eq!(
            reloader.poll(),
            Some(parsed("-12")),
            "back to the default file"
        );
    }

    #[test]
    fn with_no_candidate_left_the_last_graph_stays() {
        let dir = TempDir::new("endpoint-none");
        write(&endpoint_file(&dir), &gain_config(MINUS_6_DB));
        let mut reloader = endpoint_reloader(&dir);
        assert!(reloader.load_initial().is_some());

        fs::remove_file(endpoint_file(&dir)).unwrap();
        assert!(reloader.poll().is_none());
        assert!(reloader.poll().is_none());
    }

    // --- the shared memory (M4 step 1) ---

    use sfx_ipc::SharedFile;
    use sfx_ipc::layout::{MODE_ACTIVE, MODE_STOPPED, key_hash};
    use std::sync::atomic::Ordering::Acquire;

    fn live_effect(dir: &TempDir) -> EngineEffect {
        EngineEffect::new(dir.config())
            .with_poll_interval(FAST)
            .with_live_file(dir.0.join("live.bin"))
    }

    fn tray_view(dir: &TempDir) -> SharedFile {
        SharedFile::open_or_create(&dir.0.join("live.bin")).unwrap()
    }

    /// Waits until `condition` holds; fails after five seconds.
    fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "never happened: {what}");
            thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn a_locked_stream_is_published_and_its_heartbeat_runs() {
        let dir = TempDir::new("live-status");
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        let status = &tray.block().status;
        assert_eq!(status.mode.load(Acquire), MODE_ACTIVE);
        assert_eq!(status.sample_rate.load(Acquire), 48_000);
        wait_for("a heartbeat", || status.heartbeat.load(Acquire) >= 3);
    }

    #[test]
    fn a_live_value_written_by_the_tray_is_noticed_while_the_audio_runs() {
        let dir = TempDir::new("live-value");
        write(&dir.config(), &gain_config(MINUS_6_DB));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);

        tray.block()
            .live
            .set(key_hash("pre.gain_db"), -3.0)
            .unwrap();
        wait_for("the value to be noticed", || {
            tray.block().status.live_seen.load(Acquire) == 1
        });
        assert!(
            block(&mut effect, 1.0)
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-4),
            "step 1 only notices live values, it does not apply them yet"
        );
    }

    #[test]
    fn releasing_the_stream_marks_it_stopped_and_stops_the_heartbeat() {
        let dir = TempDir::new("live-release");
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        effect.release();
        let status = &tray.block().status;
        assert_eq!(status.mode.load(Acquire), MODE_STOPPED);
        let beat = status.heartbeat.load(Acquire);
        thread::sleep(FAST * 5);
        assert_eq!(status.heartbeat.load(Acquire), beat);
    }

    #[test]
    fn a_shared_file_that_cannot_be_opened_does_not_touch_the_audio() {
        let dir = TempDir::new("live-missing-folder");
        write(&dir.config(), &gain_config(MINUS_6_DB));
        let mut effect = EngineEffect::new(dir.config())
            .with_poll_interval(FAST)
            .with_live_file(dir.0.join("no-such-folder").join("live.bin"));
        effect.prepare(STEREO_48K);
        assert!(
            block(&mut effect, 1.0)
                .iter()
                .all(|s| (s - 0.5).abs() < 1e-4)
        );
    }

    // --- live values (M4 step 1b) ---

    fn named_gain(gain_db: &str) -> String {
        format!(
            r#"{{ "version": 1, "headroom": "off", "chain": [
                {{ "type": "preamp", "id": "pre", "gain_db": {gain_db} }} ] }}"#
        )
    }

    fn stats(effect: &EngineEffect) -> sfx_engine::RunnerStats {
        effect.runner.as_ref().unwrap().stats()
    }

    fn set_live(tray: &SharedFile, path: &str, value: f32) {
        tray.block().live.set(key_hash(path), value).unwrap();
    }

    #[test]
    fn a_live_value_changes_the_sound_with_a_glide_and_without_a_new_graph() {
        let dir = TempDir::new("live-glide");
        write(&dir.config(), &named_gain("-12"));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        let settled = block(&mut effect, 1.0);
        let before = settled[settled.len() - 1];

        set_live(&tray, "pre.gain_db", -6.0206);
        let heard = run_until(&mut effect, 0.5);

        let slope = (0.5 - before) / 480.0;
        let biggest_step = heard
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            biggest_step <= slope * 1.1,
            "step {biggest_step} against slope {slope}"
        );
        let stats = stats(&effect);
        assert_eq!((stats.swaps, stats.changes), (0, 1), "{stats:?}");
    }

    #[test]
    fn a_new_file_is_built_with_the_live_values_still_on_top() {
        let dir = TempDir::new("live-reload");
        write(&dir.config(), &named_gain("-12"));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        set_live(&tray, "pre.gain_db", -6.0206);
        run_until(&mut effect, 0.5);

        write(&dir.config(), &named_gain("-20"));
        wait_for("the new file", || {
            block(&mut effect, 1.0);
            stats(&effect).swaps >= 1
        });
        run_until(&mut effect, 0.5);
    }

    #[test]
    fn a_new_generation_drops_the_live_values() {
        let dir = TempDir::new("live-generation");
        write(&dir.config(), &named_gain("-12"));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        set_live(&tray, "pre.gain_db", -6.0206);
        run_until(&mut effect, 0.5);

        // What the tray does after it saved the file: empty the table, then raise the number.
        tray.block().live.clear();
        tray.block()
            .header
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        run_until(&mut effect, 0.251_19);
    }

    #[test]
    fn saving_the_live_values_into_the_file_does_not_move_the_sound() {
        // What the tray does for `save`: the file with the live values in it, then an empty
        // table, then a new generation. The file is only looked at every 300 ms here, the
        // shared memory every 10 ms: the sound must not go back to the old file in between.
        let dir = TempDir::new("live-save");
        write(&dir.config(), &named_gain("-12"));
        let mut effect = EngineEffect::new(dir.config())
            .with_poll_interval(Duration::from_millis(300))
            .with_live_file(dir.0.join("live.bin"));
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        set_live(&tray, "pre.gain_db", -6.0206);
        run_until(&mut effect, 0.5);

        write(&dir.config(), &named_gain(MINUS_6_DB));
        tray.block().live.clear();
        tray.block()
            .header
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::Release);

        let until = Instant::now() + Duration::from_millis(450);
        let mut worst = 0.0_f32;
        while Instant::now() < until {
            for sample in block(&mut effect, 1.0) {
                worst = worst.max((sample - 0.5).abs());
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(worst < 0.01, "the sound moved by {worst}");
    }

    #[test]
    fn a_live_value_that_changes_which_nodes_exist_swaps_the_graph() {
        let dir = TempDir::new("live-structure");
        write(
            &dir.config(),
            r#"{ "version": 1, "headroom": "off", "chain": [ { "type": "eq", "id": "eq",
                "bands": [ { "type": "peaking", "freq": 1000, "gain_db": 0 } ] } ] }"#,
        );
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        set_live(&tray, "eq.band0.gain_db", 6.0);
        wait_for("a new graph", || {
            block(&mut effect, 0.1);
            stats(&effect).swaps == 1
        });
    }

    #[test]
    fn a_live_key_that_matches_nothing_is_noticed_and_ignored() {
        let dir = TempDir::new("live-unknown");
        write(&dir.config(), &named_gain("-12"));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        set_live(&tray, "nobody.gain_db", 5.0);
        wait_for("the value to be noticed", || {
            tray.block().status.live_seen.load(Acquire) == 1
        });
        let out = block(&mut effect, 1.0);
        assert!(out.iter().all(|s| (s - 0.251_19).abs() < 1e-3));
        assert_eq!(stats(&effect).changes, 0);
    }

    #[test]
    fn the_audio_side_publishes_its_levels_and_counters() {
        let dir = TempDir::new("live-levels");
        write(&dir.config(), &named_gain("-6.0206"));
        let mut effect = live_effect(&dir);
        effect.prepare(STEREO_48K);
        let tray = tray_view(&dir);
        block(&mut effect, 0.8);
        let meters = &tray.block().meters;
        assert!((f32::from_bits(meters.in_peak[0].load(Acquire)) - 0.8).abs() < 1e-6);
        assert!((f32::from_bits(meters.out_peak[0].load(Acquire)) - 0.4).abs() < 1e-3);
        assert_eq!(tray.block().status.blocks.load(Acquire), 1);
    }
}
