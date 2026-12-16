//! The thread that talks to the tray (D-75). The interface sends it [`Command`]s and reads the
//! [`Event`]s it queues; the blocking pipe client of `sfx-ipc` lives only on this thread, so a
//! slow answer never freezes the window and `tokio` stays out of the interface.
//!
//! What the thread does by itself: connect (and again after a loss), load everything the
//! window shows, ask for the meters about 20 times a second, look twice a second whether
//! something else changed the config, and coalesce live values (only the latest value of a
//! path is sent). Live values are written into the config file by the thread itself once they
//! have been still for a moment (`AUTOSAVE_AFTER`), so what is heard is also what is kept.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;
use sfx_ipc::client::{ClientError, PipeClient};
use sfx_ipc::protocol::{
    ConfigGetResult, ConfigSetResult, CostResult, DevicesResult, PresetsResult, SpectrumResult,
    StatusResult, code,
};

/// How often the thread looks at the commands when nothing else is due.
const TICK: Duration = Duration::from_millis(5);
/// The meters are asked for as often as this at most (the tray's answer takes about 40 ms).
const STATUS_EVERY: Duration = Duration::from_millis(33);
/// The spectrum is asked for this often while it is shown; the engine makes a new one about
/// every 50 ms and the tray answers at once.
const SPECTRUM_EVERY: Duration = Duration::from_millis(50);
/// What the chain costs is asked for this often while the window is open; the engine averages
/// over about this long.
const COST_EVERY: Duration = Duration::from_millis(500);
/// How often the config is compared with the one the window shows.
const CHANGE_CHECK_EVERY: Duration = Duration::from_millis(500);
const RECONNECT_EVERY: Duration = Duration::from_secs(1);
/// Live values are saved into the config file this long after the last one moved.
pub const AUTOSAVE_AFTER: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Reads everything again.
    Load,
    /// Works on another endpoint (a GUID from `devices`; `None` lets the tray choose) and
    /// reads everything again.
    SelectDevice(Option<String>),
    /// Moves a live value (`set`); a later value of the same path replaces an earlier one that
    /// was not sent yet.
    Live { path: String, value: f32 },
    /// Sends the whole chain (`config_set`).
    Push { revision: String, config: Value },
    /// Applies a preset and reads everything again.
    ApplyPreset(String),
    /// Saves the sound as a preset of that name.
    SavePreset { name: String, force: bool },
    /// Starts or stops asking for the spectrum. Asking is what makes the engine compute it.
    Spectrum(bool),
    /// Starts or stops asking what the chain costs (D-85). Asking is what makes the engine time.
    Cost(bool),
}

/// Everything the window shows, as read from the tray.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// The endpoint asked for, `None` when the tray chose.
    pub device: Option<String>,
    /// `None` when the endpoint has no config yet; the first `Push` then starts at
    /// `REVISION_NONE`.
    pub config: Option<ConfigGetResult>,
    /// The answer of `effect_types`, for `Catalog::from_value`.
    pub effect_types: Value,
    pub devices: DevicesResult,
    pub presets: PresetsResult,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Connected,
    /// The pipe is gone (the tray stopped or did not answer); the thread tries again by itself.
    Disconnected(String),
    Loaded(Box<Snapshot>),
    /// The meters and the live values.
    Status(Box<StatusResult>),
    /// The spectrum before and after the chain (only while `Command::Spectrum(true)` is on).
    Spectrum(Box<SpectrumResult>),
    /// What the chain costs, as the engine measured it.
    Cost(Box<CostResult>),
    /// Something else changed the config: this is the new one.
    Changed(Box<ConfigGetResult>),
    Pushed(Box<ConfigSetResult>),
    PresetSaved(String),
    /// The live values were written into the config file; it is now at this revision.
    Saved(String),
    /// The tray said no to a command; `code` is one of `sfx_ipc::protocol::code`.
    Refused {
        what: &'static str,
        code: String,
        message: String,
    },
}

#[derive(Debug)]
pub struct Link {
    commands: Sender<Message>,
    events: Receiver<Event>,
    thread: Option<JoinHandle<()>>,
}

enum Message {
    Command(Command),
    Stop,
}

impl Link {
    /// Starts the thread. `wake` is called (from that thread) after every event queued, so a
    /// window can ask for a new frame.
    pub fn spawn(pipe: &str, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (commands, command_queue) = mpsc::channel();
        let (event_sender, events) = mpsc::channel();
        let mut worker = Worker::new(pipe, event_sender, Arc::new(wake));
        let thread = std::thread::Builder::new()
            .name("sfx-ui-link".into())
            .spawn(move || worker.run(&command_queue))
            .ok();
        Self {
            commands,
            events,
            thread,
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(Message::Command(command));
    }

    /// The events queued so far, oldest first.
    pub fn events(&self) -> impl Iterator<Item = Event> + '_ {
        self.events.try_iter()
    }

    /// Waits for the next event; for tests and for a caller with nothing else to do.
    pub fn next_event(&self, timeout: Duration) -> Option<Event> {
        self.events.recv_timeout(timeout).ok()
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.commands.send(Message::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Worker {
    pipe: String,
    device: Option<String>,
    client: Option<PipeClient>,
    events: Sender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// The revision of the config the window shows, to notice a change by someone else.
    known_revision: Option<String>,
    last_status: Instant,
    last_check: Instant,
    last_connect: Option<Instant>,
    /// The code of the last refusal of `status`, so that a refusal that repeats is said once.
    status_refusal: Option<String>,
    /// The same for `spectrum`.
    spectrum_refusal: Option<String>,
    /// Whether the window shows the spectrum, and when it was asked for last.
    spectrum_on: bool,
    last_spectrum: Instant,
    /// The same for `cost`.
    cost_refusal: Option<String>,
    cost_on: bool,
    last_cost: Instant,
    /// When the last live value was sent, while it has not been saved yet.
    unsaved_since: Option<Instant>,
}

impl Worker {
    fn new(pipe: &str, events: Sender<Event>, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let now = Instant::now();
        Self {
            pipe: pipe.to_string(),
            device: None,
            client: None,
            events,
            wake,
            known_revision: None,
            last_status: now,
            last_check: now,
            last_connect: None,
            status_refusal: None,
            spectrum_refusal: None,
            spectrum_on: false,
            last_spectrum: now,
            cost_refusal: None,
            cost_on: false,
            last_cost: now,
            unsaved_since: None,
        }
    }

    fn run(&mut self, queue: &Receiver<Message>) {
        loop {
            let first = match queue.recv_timeout(TICK) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let mut batch: Vec<Message> = first.into_iter().collect();
            batch.extend(queue.try_iter());
            if !self.handle(batch) {
                return;
            }
            self.periodic();
        }
    }

    /// Works through the messages in order, sending the live values before anything that is
    /// not one, and only the latest value of each path. `false` means stop.
    fn handle(&mut self, batch: Vec<Message>) -> bool {
        let mut live: Vec<(String, f32)> = Vec::new();
        for message in batch {
            match message {
                Message::Stop => return false,
                Message::Command(Command::Live { path, value }) => {
                    match live.iter_mut().find(|(known, _)| *known == path) {
                        Some(entry) => entry.1 = value,
                        None => live.push((path, value)),
                    }
                }
                Message::Command(other) => {
                    self.send_live(std::mem::take(&mut live));
                    self.command(other);
                }
            }
        }
        self.send_live(live);
        true
    }

    fn send_live(&mut self, live: Vec<(String, f32)>) {
        for (path, value) in live {
            // One refusal (no engine running, say) is enough for this batch.
            if self
                .call("set", |client| client.set(&path, value))
                .is_none()
            {
                return;
            }
            self.unsaved_since = Some(Instant::now());
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Load => self.load(),
            Command::SelectDevice(device) => {
                self.client = self
                    .client
                    .take()
                    .map(|client| client.with_endpoint(device.as_deref()));
                self.device = device;
                self.load();
            }
            Command::Live { .. } => {}
            Command::Spectrum(on) => {
                self.spectrum_on = on;
                self.spectrum_refusal = None;
                // The first one at once, not after the next interval.
                self.last_spectrum = Instant::now()
                    .checked_sub(SPECTRUM_EVERY)
                    .unwrap_or_else(Instant::now);
            }
            Command::Cost(on) => {
                self.cost_on = on;
                self.cost_refusal = None;
                self.last_cost = Instant::now()
                    .checked_sub(COST_EVERY)
                    .unwrap_or_else(Instant::now);
            }
            Command::Push { revision, config } => {
                if let Some(done) =
                    self.call("config_set", |client| client.config_set(&revision, &config))
                {
                    self.known_revision = Some(done.revision.clone());
                    self.emit(Event::Pushed(Box::new(done)));
                }
            }
            Command::ApplyPreset(name) => {
                if self
                    .call("preset_apply", |client| client.preset_apply(&name))
                    .is_some()
                {
                    self.load();
                }
            }
            Command::SavePreset { name, force } => {
                if self
                    .call("save", |client| client.save(Some(&name), force))
                    .is_some()
                {
                    self.emit(Event::PresetSaved(name));
                    self.load();
                }
            }
        }
    }

    fn load(&mut self) {
        self.unsaved_since = None;
        let Some(types) = self.call("effect_types", |c| c.effect_types()) else {
            return;
        };
        let Some(devices) = self.call("devices", |c| c.devices()) else {
            return;
        };
        let Some(presets) = self.call("presets", |c| c.presets()) else {
            return;
        };
        // A missing config is an answer, not a failure: the window starts from an empty chain.
        let config = match self.client.as_mut().map(PipeClient::config_get) {
            Some(Ok(got)) => Some(got),
            Some(Err(ClientError::Remote { code: c, .. })) if c == code::NO_CONFIG => None,
            Some(Err(error)) => {
                self.failed("config_get", error);
                return;
            }
            None => return,
        };
        self.known_revision = config.as_ref().map(|got| got.revision.clone());
        self.emit(Event::Loaded(Box::new(Snapshot {
            device: self.device.clone(),
            config,
            effect_types: types.effect_types,
            devices,
            presets,
        })));
    }

    /// What is due without a command: connecting, the meters, the look for a change.
    fn periodic(&mut self) {
        if self.client.is_none() {
            self.try_connect();
            return;
        }
        self.autosave();
        if self.last_status.elapsed() >= STATUS_EVERY {
            if let Some(status) = self.call("status", |c| c.status()) {
                self.status_refusal = None;
                self.emit(Event::Status(Box::new(status)));
            }
            self.last_status = Instant::now();
        }
        if self.client.is_some()
            && self.spectrum_on
            && self.last_spectrum.elapsed() >= SPECTRUM_EVERY
        {
            self.last_spectrum = Instant::now();
            if let Some(spectrum) = self.call("spectrum", |c| c.spectrum()) {
                self.spectrum_refusal = None;
                self.emit(Event::Spectrum(Box::new(spectrum)));
            }
        }
        if self.client.is_some() && self.cost_on && self.last_cost.elapsed() >= COST_EVERY {
            self.last_cost = Instant::now();
            if let Some(cost) = self.call("cost", |c| c.cost()) {
                self.cost_refusal = None;
                self.emit(Event::Cost(Box::new(cost)));
            }
        }
        if self.client.is_some() && self.last_check.elapsed() >= CHANGE_CHECK_EVERY {
            self.last_check = Instant::now();
            self.look_for_change();
        }
    }

    /// Writes the live values into the config file once they have been still for a moment.
    fn autosave(&mut self) {
        if !self
            .unsaved_since
            .is_some_and(|at| at.elapsed() >= AUTOSAVE_AFTER)
        {
            return;
        }
        self.unsaved_since = None;
        if self
            .call("save", |client| client.save(None, false))
            .is_none()
        {
            return;
        }
        if let Some(got) = self.call("config_get", |client| client.config_get()) {
            self.known_revision = Some(got.revision.clone());
            self.emit(Event::Saved(got.revision));
        }
    }

    fn look_for_change(&mut self) {
        let Some(Ok(got)) = self.client.as_mut().map(PipeClient::config_get) else {
            return;
        };
        if self.known_revision.as_deref() != Some(got.revision.as_str()) {
            self.known_revision = Some(got.revision.clone());
            self.emit(Event::Changed(Box::new(got)));
        }
    }

    fn try_connect(&mut self) {
        if self
            .last_connect
            .is_some_and(|at| at.elapsed() < RECONNECT_EVERY)
        {
            return;
        }
        self.last_connect = Some(Instant::now());
        if let Ok(client) = PipeClient::connect(&self.pipe) {
            self.client = Some(client.with_endpoint(self.device.as_deref()));
            self.emit(Event::Connected);
            self.load();
        }
    }

    /// Runs one call. A refusal of the tray becomes an event; a broken pipe drops the client so
    /// that `periodic` connects again. `None` in both cases.
    fn call<T>(
        &mut self,
        what: &'static str,
        run: impl FnOnce(&mut PipeClient) -> Result<T, ClientError>,
    ) -> Option<T> {
        let client = self.client.as_mut()?;
        match run(client) {
            Ok(value) => Some(value),
            Err(error) => {
                self.failed(what, error);
                None
            }
        }
    }

    fn failed(&mut self, what: &'static str, error: ClientError) {
        match error {
            ClientError::Remote { code, message } => {
                let last = match what {
                    "status" => Some(&mut self.status_refusal),
                    "spectrum" => Some(&mut self.spectrum_refusal),
                    "cost" => Some(&mut self.cost_refusal),
                    _ => None,
                };
                if let Some(last) = last {
                    if last.as_deref() == Some(code.as_str()) {
                        return;
                    }
                    *last = Some(code.clone());
                }
                self.emit(Event::Refused {
                    what,
                    code,
                    message,
                });
            }
            other => {
                self.client = None;
                self.last_connect = Some(Instant::now());
                self.emit(Event::Disconnected(other.to_string()));
            }
        }
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        (self.wake)();
    }
}
