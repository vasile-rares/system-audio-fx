//! The window's state and what happens to it: events from the tray, edits of the chain, drags,
//! typed values. Drawing is in `view/` (the screens).

mod paint;
mod panels;

use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, Entity, FocusHandle, Focusable, Pixels, Render, Window, WindowAppearance, div,
    point, prelude::*, px, size,
};
use gpui_component::input::{InputEvent, InputState};
use sfx_engine::Node;
use sfx_ipc::protocol::{DeviceEntry, EndpointStatus, EngineState, PresetEntry, code};
use sfx_ui::catalog::Catalog;
use sfx_ui::chain::{Chain, ChainError, Edit, Field, get};
use sfx_ui::compare::{Compare, Slot};
use sfx_ui::cost::Cost;
use sfx_ui::fmt;
use sfx_ui::history::{History, Mark};
use sfx_ui::link::{Command, Event, Link, Snapshot};
use sfx_ui::meter::Meter;
use sfx_ui::plot::Axes;
use sfx_ui::spectrum::Spectrum;

use crate::theme::Tokens;

gpui::actions!(sfx, [UseA, UseB, UndoEdit, RedoEdit]);

/// The window's key context, and where undo and redo of the chain apply: not while a text field
/// has the keyboard, where the same keys undo the text.
pub const WINDOW_CONTEXT: &str = "SfxWindow";
pub const NOT_TYPING: &str = "SfxWindow && !Input";

const PUMP_EVERY: Duration = Duration::from_millis(16);
const NOTICE_FOR: Duration = Duration::from_secs(6);
/// How close (in pixels) a click must be to a handle to take it.
const HIT_RADIUS: f32 = 16.0;
const FALLBACK_RATE: u32 = 48_000;

#[derive(Debug, Clone, PartialEq)]
pub enum Conn {
    Connecting,
    Online,
    /// The reason, as the link said it.
    Offline(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Menu {
    Device,
    Preset,
    AddEffect,
    BandKind,
    SaveAs,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Drag {
    Band(usize),
    Fader,
}

/// What the next `Loaded` means for the undo history (D-86).
#[derive(Debug, Clone, Default)]
enum OnLoad {
    /// Another device, a new read, a change from outside: the history no longer fits.
    #[default]
    Reset,
    /// The answer to saving a preset: the chain is the same.
    Keep,
    /// The answer to applying a preset: one more step, from this.
    Step(Mark, String),
}

#[derive(Debug, Clone)]
pub enum NoticeAction {
    ReplacePreset(String),
}

#[derive(Debug, Clone)]
pub struct Notice {
    pub text: String,
    pub action: Option<(String, NoticeAction)>,
    at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Freq,
    Gain,
    Q,
    Value,
    PresetName,
}

struct Fields {
    freq: Entity<InputState>,
    gain: Entity<InputState>,
    q: Entity<InputState>,
    value: Entity<InputState>,
    preset_name: Entity<InputState>,
}

impl Fields {
    fn get(&self, kind: FieldKind) -> &Entity<InputState> {
        match kind {
            FieldKind::Freq => &self.freq,
            FieldKind::Gain => &self.gain,
            FieldKind::Q => &self.q,
            FieldKind::Value => &self.value,
            FieldKind::PresetName => &self.preset_name,
        }
    }
}

/// What the dragged effect row carries.
#[derive(Clone)]
pub struct DraggedNode {
    pub index: usize,
    pub label: String,
}

impl Render for DraggedNode {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let tokens = Tokens::new(is_dark(window));
        div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .bg(tokens.raised)
            .border_1()
            .border_color(tokens.accent)
            .text_color(tokens.text)
            .shadow_lg()
            .child(self.label.clone())
    }
}

impl Focusable for SfxView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

pub fn is_dark(window: &Window) -> bool {
    matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

pub struct SfxView {
    /// The window's own focus, so that the key shortcuts work wherever the mouse last clicked.
    focus: FocusHandle,
    link: Link,
    conn: Conn,
    chain: Chain,
    catalog: Catalog,
    devices: Vec<DeviceEntry>,
    presets: Vec<PresetEntry>,
    device: Option<String>,
    status: Option<EndpointStatus>,
    meter_in: Meter,
    meter_out: Meter,
    /// The panel under the editor is open (it is by default); only then is the spectrum asked for.
    spectrum_on: bool,
    spectrum: Spectrum,
    /// An answer of the engine arrived, so "no spectrum" means an engine without one.
    spectrum_seen: bool,
    /// What the chain costs, as last measured by the engine (D-85).
    cost: Cost,
    /// A/B is on: the other variant of the chain is kept here (D-84).
    compare: Option<Compare>,
    /// The next `Loaded` is the answer to a preset command, not a change under our feet.
    keep_compare_on_load: bool,
    /// Undo and redo of the heard variant of the chain (D-86).
    history: History,
    on_load: OnLoad,
    selected: usize,
    band: usize,
    drag: Option<Drag>,
    /// How things were when the drag began, and what it will be called when it ends.
    drag_mark: Option<(Mark, &'static str)>,
    plot_bounds: Bounds<Pixels>,
    fader_bounds: Bounds<Pixels>,
    pushing: bool,
    push_again: bool,
    notice: Option<Notice>,
    menu: Option<Menu>,
    fields: Fields,
    fields_stale: bool,
    /// Another effect or band was picked: the fields take its values even if one has focus.
    fields_replace: bool,
    dark: bool,
    /// The name of the last preset save, kept for "Replace".
    pending_preset: Option<String>,
    /// `--theme light|dark`, for looking at one theme without changing Windows.
    forced_dark: Option<bool>,
}

fn input(window: &mut Window, cx: &mut Context<SfxView>) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx))
}

impl SfxView {
    pub fn new(
        pipe: &str,
        theme: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fields = Fields {
            freq: input(window, cx),
            gain: input(window, cx),
            q: input(window, cx),
            value: input(window, cx),
            preset_name: input(window, cx),
        };
        for kind in [
            FieldKind::Freq,
            FieldKind::Gain,
            FieldKind::Q,
            FieldKind::Value,
            FieldKind::PresetName,
        ] {
            let state = fields.get(kind).clone();
            cx.subscribe_in(
                &state,
                window,
                move |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::PressEnter { .. } => this.commit(kind, window, cx),
                    InputEvent::Blur if kind != FieldKind::PresetName => {
                        this.commit(kind, window, cx);
                    }
                    _ => {}
                },
            )
            .detach();
        }
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        crate::apply_theme(Tokens::new(theme.unwrap_or(true)), cx);

        let link = Link::spawn(pipe, || {});
        link.send(Command::Spectrum(true));
        link.send(Command::Cost(true));
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PUMP_EVERY).await;
                if this
                    .update_in(cx, |this, window, cx| this.pump(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            focus,
            link,
            conn: Conn::Connecting,
            chain: Chain::empty(),
            catalog: Catalog::builtin(),
            devices: Vec::new(),
            presets: Vec::new(),
            device: None,
            status: None,
            meter_in: Meter::default(),
            meter_out: Meter::default(),
            spectrum_on: true,
            spectrum: Spectrum::default(),
            spectrum_seen: false,
            cost: Cost::default(),
            compare: None,
            keep_compare_on_load: false,
            history: History::default(),
            on_load: OnLoad::Reset,
            selected: 0,
            band: 0,
            drag: None,
            drag_mark: None,
            plot_bounds: Bounds {
                origin: point(px(0.0), px(0.0)),
                size: size(px(760.0), px(320.0)),
            },
            fader_bounds: Bounds {
                origin: point(px(0.0), px(0.0)),
                size: size(px(560.0), px(40.0)),
            },
            pushing: false,
            push_again: false,
            notice: None,
            menu: None,
            fields,
            fields_stale: true,
            fields_replace: false,
            dark: theme.unwrap_or(true),
            pending_preset: None,
            forced_dark: theme,
        }
    }

    // --- what the screens ask ---

    pub(crate) fn tokens(&self) -> Tokens {
        Tokens::new(self.dark)
    }

    pub(crate) fn axes(&self) -> Axes {
        Axes::new(
            f32::from(self.plot_bounds.size.width),
            f32::from(self.plot_bounds.size.height),
        )
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        match &self.status {
            Some(status) if status.sample_rate > 0 => status.sample_rate,
            _ => FALLBACK_RATE,
        }
    }

    pub(crate) fn selected_node(&self) -> Option<&Node> {
        self.chain.nodes().get(self.selected)
    }

    pub(crate) fn engine_state(&self) -> Option<EngineState> {
        self.status.as_ref().map(|status| status.engine)
    }

    /// The installed engine is older than this window (D-81).
    pub(crate) fn engine_outdated(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(sfx_ui::engine::is_outdated)
    }

    pub(crate) fn device_name(&self) -> String {
        let id = self.device.clone().or_else(|| {
            self.devices
                .iter()
                .find(|d| d.is_default)
                .map(|d| d.id.clone())
        });
        id.and_then(|id| {
            self.devices
                .iter()
                .find(|d| d.id == id)
                .map(|d| d.name.clone())
        })
        .unwrap_or_else(|| "Playback device".to_string())
    }

    // --- events from the tray ---

    fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dark = self.forced_dark.unwrap_or_else(|| is_dark(window));
        let mut changed = dark != self.dark;
        if changed {
            self.dark = dark;
            crate::apply_theme(self.tokens(), cx);
        }
        let events: Vec<Event> = self.link.events().collect();
        changed |= !events.is_empty();
        for event in events {
            self.handle(event);
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.at.elapsed() > NOTICE_FOR)
        {
            self.notice = None;
            changed = true;
        }
        if self.fields_stale {
            self.sync_fields(window, cx);
            changed = true;
        }
        let now = Instant::now();
        changed |= self.spectrum_on && !self.spectrum.waiting(now);
        changed |= self
            .meter_in
            .levels(now)
            .into_iter()
            .chain(self.meter_out.levels(now))
            .any(|level| level > 0.0);
        if changed {
            cx.notify();
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Connected => {}
            Event::Disconnected(reason) => {
                self.conn = Conn::Offline(reason);
                self.status = None;
                self.meter_in.clear();
                self.meter_out.clear();
                self.clear_spectrum();
                self.cost.clear();
            }
            Event::Cost(result) => self.cost.update(&result, Instant::now()),
            Event::Spectrum(result) => {
                self.spectrum_seen = true;
                self.spectrum.update(&result, Instant::now());
            }
            Event::Loaded(snapshot) => self.loaded(*snapshot),
            Event::Status(result) => self.status_arrived(result.endpoints),
            Event::Changed(got) => match Chain::from_result(&got) {
                Ok(chain) => {
                    let compared = self.compare.take().is_some();
                    self.chain = chain;
                    self.forget_history();
                    self.keep_selection();
                    self.say(if compared {
                        "Something else changed the sound, so A/B ended. This is the new one."
                    } else {
                        "Something else changed the sound. This is the new one."
                    });
                }
                Err(error) => self.say(format!("Could not read the new settings: {error}")),
            },
            Event::Pushed(done) => {
                self.chain.accepted(&done.revision);
                self.pushing = false;
                if let Some(warning) = done.warnings.first() {
                    self.say(warning.clone());
                }
                if std::mem::take(&mut self.push_again) {
                    self.push();
                }
            }
            Event::Saved(revision) => self.chain.accepted(&revision),
            Event::PresetSaved(name) => self.say(format!("Saved the preset {name}")),
            Event::Refused {
                what,
                code: refusal,
                message,
            } => self.refused(what, &refusal, message),
        }
    }

    fn loaded(&mut self, snapshot: Snapshot) {
        self.conn = Conn::Online;
        self.device = snapshot.device;
        if let Ok(catalog) = Catalog::from_value(snapshot.effect_types) {
            self.catalog = catalog;
        }
        self.devices = snapshot.devices.devices;
        self.presets = snapshot.presets.presets;
        self.pushing = false;
        self.push_again = false;
        if self.compare.is_some() && !std::mem::take(&mut self.keep_compare_on_load) {
            self.compare = None;
            self.say("A/B ended: the settings were read again.");
        }
        self.keep_compare_on_load = false;
        self.chain = match snapshot.config {
            Some(got) => match Chain::from_result(&got) {
                Ok(chain) => chain,
                Err(error) => {
                    self.say(format!("Could not read the settings: {error}"));
                    Chain::empty()
                }
            },
            None => Chain::empty(),
        };
        match std::mem::take(&mut self.on_load) {
            OnLoad::Reset => self.forget_history(),
            OnLoad::Keep => {}
            OnLoad::Step(before, label) => self.record(before, label, false),
        }
        self.keep_selection();
    }

    fn status_arrived(&mut self, endpoints: Vec<EndpointStatus>) {
        let wanted = self.device.clone().or_else(|| {
            self.devices
                .iter()
                .find(|d| d.is_default)
                .map(|d| d.id.clone())
        });
        let found = endpoints
            .iter()
            .position(|e| Some(&e.id) == wanted.as_ref())
            .unwrap_or(0);
        self.status = endpoints.into_iter().nth(found);
        let now = Instant::now();
        match self.status.as_ref().and_then(|s| s.meters.as_ref()) {
            Some(meters) => {
                self.meter_in.update(&meters.in_peak, now);
                self.meter_out.update(&meters.out_peak, now);
            }
            None => {
                self.meter_in.clear();
                self.meter_out.clear();
            }
        }
    }

    fn clear_spectrum(&mut self) {
        self.spectrum.clear();
        self.spectrum_seen = false;
    }

    pub(crate) fn toggle_spectrum(&mut self) {
        self.spectrum_on = !self.spectrum_on;
        self.link.send(Command::Spectrum(self.spectrum_on));
        self.clear_spectrum();
    }

    fn refused(&mut self, what: &str, refusal: &str, message: String) {
        // The figures are asked for all the time: their refusals say nothing about a preset.
        if !matches!(what, "spectrum" | "cost") {
            self.keep_compare_on_load = false;
            self.on_load = OnLoad::Reset;
        }
        match (what, refusal) {
            // No audio is running, so there is nobody to glide: write the file instead.
            ("set", _) => self.push(),
            // No engine yet: the panel says it waits for audio, the header shows no figures.
            ("spectrum" | "cost", _) => {}
            ("config_set", code::CONFIG_CHANGED) => {
                self.pushing = false;
                self.push_again = false;
                self.say("Something else changed the sound first. Your last edit was not kept.");
                self.link.send(Command::Load);
            }
            ("config_set", _) => {
                self.pushing = false;
                self.push_again = false;
                self.say(message);
            }
            ("save", code::PRESET_EXISTS) => {
                let name = self.pending_preset.clone().unwrap_or_default();
                self.say_with(
                    format!("A preset named {name} already exists."),
                    Some(("Replace".to_string(), NoticeAction::ReplacePreset(name))),
                );
            }
            (_, _) => self.say(message),
        }
    }

    // --- notices ---

    fn say(&mut self, text: impl Into<String>) {
        self.say_with(text, None);
    }

    fn say_with(&mut self, text: impl Into<String>, action: Option<(String, NoticeAction)>) {
        self.notice = Some(Notice {
            text: text.into(),
            action,
            at: Instant::now(),
        });
    }

    fn failed(&mut self, error: ChainError) {
        self.say(error.to_string());
    }

    // --- sending ---

    fn keep_selection(&mut self) {
        let count = self.chain.nodes().len();
        self.selected = self.selected.min(count.saturating_sub(1));
        let bands = match self.selected_node() {
            Some(Node::Eq { bands, .. }) => bands.len(),
            _ => 0,
        };
        self.band = self.band.min(bands.saturating_sub(1));
        self.fields_stale = true;
    }

    fn push(&mut self) {
        if self.pushing {
            self.push_again = true;
            return;
        }
        self.pushing = true;
        // The chain goes out whole anyway: the moment to name the effects that have no id, so
        // from now on their values move live (D-82).
        self.chain.assign_missing_ids();
        self.link.send(Command::Push {
            revision: self.chain.revision().to_string(),
            config: self.chain.to_value(),
        });
    }

    fn apply(&mut self, edits: impl IntoIterator<Item = Edit>) {
        let mut structure = false;
        for edit in edits {
            match edit {
                Edit::Live { path, value } => self.link.send(Command::Live { path, value }),
                Edit::Structure => structure = true,
            }
        }
        if structure {
            self.push();
        }
        self.fields_stale = true;
    }

    /// The edit of a structural change: the whole chain goes to the tray.
    fn structure_changed(&mut self) {
        self.keep_selection();
        self.push();
    }

    // --- undo and redo ---

    /// The chain and the selection as they are now, taken before a gesture changes them.
    fn mark(&self) -> Mark {
        Mark {
            config: self.chain.config().clone(),
            selected: self.selected,
            band: self.band,
        }
    }

    /// A gesture ended: it becomes a step when it changed the chain. `merge`: quick repeats of
    /// the same kind are one step.
    fn record(&mut self, before: Mark, label: impl Into<String>, merge: bool) {
        self.history
            .record(before, label, self.chain.config(), Instant::now(), merge);
    }

    fn forget_history(&mut self) {
        self.history.clear();
        self.drag_mark = None;
    }

    pub(crate) fn undo_label(&self) -> Option<&str> {
        self.history.undo_label()
    }

    pub(crate) fn redo_label(&self) -> Option<&str> {
        self.history.redo_label()
    }

    pub(crate) fn undo(&mut self) {
        self.travel(false);
    }

    pub(crate) fn redo(&mut self) {
        self.travel(true);
    }

    /// One step back (or forward again): the chain as it was goes to the engine whole.
    fn travel(&mut self, forward: bool) {
        if self.dragging() || self.conn != Conn::Online {
            return;
        }
        let now = self.mark();
        let step = if forward {
            self.history.redo(now)
        } else {
            self.history.undo(now)
        };
        let Some(step) = step else { return };
        let mut config = step.mark.config;
        self.chain.swap_config(&mut config);
        self.selected = step.mark.selected;
        self.band = step.mark.band;
        self.menu = None;
        self.say(format!(
            "{}: {}",
            if forward { "Redid" } else { "Undid" },
            step.label
        ));
        self.switched();
    }

    // --- the signal path ---

    pub(crate) fn select(&mut self, index: usize) {
        self.selected = index;
        self.band = 0;
        self.menu = None;
        self.keep_selection();
        self.fields_replace = true;
    }

    pub(crate) fn add_effect(&mut self, kind: &str) {
        let Some(kind) = self.catalog.effect(kind).cloned() else {
            return;
        };
        let end = self.chain.nodes().len();
        let before = self.mark();
        match self.chain.add_effect(&kind, end) {
            Ok(at) => {
                self.selected = at;
                self.band = 0;
                self.menu = None;
                self.structure_changed();
                self.record(before, "added an effect", false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn remove_node(&mut self, index: usize) {
        let before = self.mark();
        match self.chain.remove_node(index) {
            Ok(()) => {
                if index < self.selected {
                    self.selected -= 1;
                }
                self.structure_changed();
                self.record(before, "removed an effect", false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn toggle_bypass(&mut self, index: usize) {
        let bypassed = self.chain.nodes().get(index).is_some_and(Node::bypassed);
        let before = self.mark();
        match self.chain.set_bypass(index, !bypassed) {
            Ok(()) => {
                self.structure_changed();
                let label = if bypassed {
                    "switched an effect back on"
                } else {
                    "bypassed an effect"
                };
                self.record(before, label, false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn move_node(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        let was_selected = self.selected == from;
        let before = self.mark();
        match self.chain.move_node(from, to) {
            Ok(at) => {
                if was_selected {
                    self.selected = at;
                }
                self.structure_changed();
                self.record(before, "moved an effect", false);
            }
            Err(error) => self.failed(error),
        }
    }

    // --- bands ---

    pub(crate) fn add_band(&mut self) {
        let before = self.mark();
        match self.chain.add_band(self.selected, "peaking", &self.catalog) {
            Ok(at) => {
                self.band = at;
                self.structure_changed();
                self.record(before, "added a band", false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn add_band_at(&mut self, hz: f32, db: f32) {
        let index = self.selected;
        let Ok(at) = self.chain.add_band(index, "peaking", &self.catalog) else {
            return;
        };
        self.band = at;
        let _ = self.chain.drag_band(index, at, hz, db, &self.catalog);
        self.structure_changed();
    }

    pub(crate) fn remove_band(&mut self) {
        let before = self.mark();
        match self.chain.remove_band(self.selected, self.band) {
            Ok(()) => {
                self.structure_changed();
                self.record(before, "removed a band", false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn change_band_kind(&mut self, kind: &str) {
        self.menu = None;
        let before = self.mark();
        match self
            .chain
            .change_band_kind(self.selected, self.band, kind, &self.catalog)
        {
            Ok(()) => {
                self.structure_changed();
                self.record(before, "changed a band's type", false);
            }
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn select_band(&mut self, band: usize) {
        self.band = band;
        self.menu = None;
        self.fields_stale = true;
        self.fields_replace = true;
    }

    // --- mouse ---

    pub(crate) fn plot_down(&mut self, position: gpui::Point<Pixels>, clicks: usize) {
        self.menu = None;
        let (x, y) = self.plot_relative(position);
        let hit = self
            .selected_node()
            .and_then(|node| self.axes().nearest_band(node, x, y, HIT_RADIUS));
        self.drag_ended();
        match hit {
            Some(band) => {
                self.band = band;
                self.drag = Some(Drag::Band(band));
                self.drag_mark = Some((self.mark(), "moved a band"));
                self.fields_stale = true;
                self.fields_replace = true;
            }
            None if clicks >= 2 => {
                let axes = self.axes();
                let before = self.mark();
                self.add_band_at(axes.hz_at(x), axes.db_at(y));
                self.drag = Some(Drag::Band(self.band));
                // The drag that follows still belongs to the same gesture.
                self.drag_mark = Some((before, "added a band"));
            }
            None => {}
        }
    }

    pub(crate) fn fader_down(&mut self, position: gpui::Point<Pixels>, clicks: usize) {
        self.menu = None;
        if clicks >= 2 {
            self.reset_value();
            return;
        }
        self.drag_ended();
        self.drag = Some(Drag::Fader);
        self.drag_mark = Some((self.mark(), "changed a value"));
        self.drag_to(position);
    }

    pub(crate) fn drag_to(&mut self, position: gpui::Point<Pixels>) {
        let index = self.selected;
        match self.drag {
            Some(Drag::Band(band)) => {
                let (x, y) = self.plot_relative(position);
                let axes = self.axes();
                match self
                    .chain
                    .drag_band(index, band, axes.hz_at(x), axes.db_at(y), &self.catalog)
                {
                    Ok(edits) => self.apply(edits),
                    Err(error) => self.failed(error),
                }
            }
            Some(Drag::Fader) => {
                let Some((spec_min, spec_max)) = self.value_range() else {
                    return;
                };
                let width = f32::from(self.fader_bounds.size.width).max(1.0);
                let x = f32::from(position.x - self.fader_bounds.origin.x);
                let fraction = (x / width).clamp(0.0, 1.0);
                let step = if spec_max - spec_min > 10.0 {
                    0.1
                } else {
                    0.01
                };
                let value = ((spec_min + fraction * (spec_max - spec_min)) / step).round() * step;
                self.set_value(value);
            }
            None => {}
        }
    }

    pub(crate) fn drag_ended(&mut self) -> bool {
        if let Some((before, label)) = self.drag_mark.take() {
            self.record(before, label, false);
        }
        self.drag.take().is_some()
    }

    pub(crate) fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(crate) fn dragged_band(&self) -> Option<usize> {
        match self.drag {
            Some(Drag::Band(band)) => Some(band),
            _ => None,
        }
    }

    pub(crate) fn scroll_q(&mut self, position: gpui::Point<Pixels>, lines: f32) {
        let (x, y) = self.plot_relative(position);
        let band = self.dragged_band().or_else(|| {
            self.selected_node()
                .and_then(|node| self.axes().nearest_band(node, x, y, HIT_RADIUS))
        });
        let Some(band) = band else { return };
        self.band = band;
        let before = self.mark();
        match self
            .chain
            .scale_q(self.selected, band, (lines * 0.004).exp(), &self.catalog)
        {
            Ok(edit) => {
                self.apply([edit]);
                // Dragging a band at the same time: the drag's own step takes this too. Else the
                // wheel turns many times for one move, and those are one step.
                if self.drag_mark.is_none() {
                    self.record(before, "changed a Q", true);
                }
            }
            // A shelf or a filter without a Q: the wheel has nothing to do there.
            Err(ChainError::NoSuchValue) => {}
            Err(error) => self.failed(error),
        }
    }

    fn plot_relative(&self, position: gpui::Point<Pixels>) -> (f32, f32) {
        (
            f32::from(position.x - self.plot_bounds.origin.x),
            f32::from(position.y - self.plot_bounds.origin.y),
        )
    }

    pub(crate) fn set_plot_bounds(&mut self, bounds: Bounds<Pixels>) -> bool {
        let moved = self.plot_bounds != bounds;
        self.plot_bounds = bounds;
        moved
    }

    pub(crate) fn set_fader_bounds(&mut self, bounds: Bounds<Pixels>) {
        self.fader_bounds = bounds;
    }

    // --- preamp and balance ---

    /// The range of the selected effect's one value.
    pub(crate) fn value_range(&self) -> Option<(f32, f32)> {
        let kind = sfx_ui::chain::node_kind(self.selected_node()?);
        let key = if kind == "balance" {
            "balance"
        } else {
            "gain_db"
        };
        self.catalog
            .node_param(kind, key)
            .map(|spec| (spec.min, spec.max))
    }

    pub(crate) fn value_default(&self) -> f32 {
        let Some(node) = self.selected_node() else {
            return 0.0;
        };
        let kind = sfx_ui::chain::node_kind(node);
        let key = if kind == "balance" {
            "balance"
        } else {
            "gain_db"
        };
        self.catalog
            .node_param(kind, key)
            .map_or(0.0, |spec| spec.default)
    }

    pub(crate) fn node_value(&self) -> Option<f32> {
        match self.selected_node()? {
            Node::Preamp { gain_db, .. } => Some(*gain_db),
            Node::Balance { balance, .. } => Some(*balance),
            Node::Eq { .. } => None,
        }
    }

    fn set_value(&mut self, value: f32) {
        match self
            .chain
            .set_node_value(self.selected, value, &self.catalog)
        {
            Ok(edit) => self.apply([edit]),
            Err(error) => self.failed(error),
        }
    }

    pub(crate) fn reset_value(&mut self) {
        let before = self.mark();
        self.set_value(self.value_default());
        self.record(before, "reset a value", false);
    }

    // --- typed values ---

    fn shown(&self, kind: FieldKind) -> Option<String> {
        let node = self.selected_node()?;
        match (kind, node) {
            (FieldKind::Value, Node::Preamp { gain_db, .. }) => Some(fmt::db(*gain_db)),
            (FieldKind::Value, Node::Balance { balance, .. }) => Some(fmt::balance(*balance)),
            (FieldKind::Freq | FieldKind::Gain | FieldKind::Q, Node::Eq { bands, .. }) => {
                let band = bands.get(self.band)?;
                let field = match kind {
                    FieldKind::Freq => Field::Freq,
                    FieldKind::Gain => Field::Gain,
                    _ => Field::Q,
                };
                let value = get(band, field)?;
                Some(match field {
                    Field::Freq => fmt::hz(value),
                    Field::Gain => fmt::db(value),
                    Field::Q => fmt::q(value),
                })
            }
            _ => None,
        }
    }

    fn sync_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fields_stale = false;
        let replace = std::mem::take(&mut self.fields_replace);
        for kind in [
            FieldKind::Freq,
            FieldKind::Gain,
            FieldKind::Q,
            FieldKind::Value,
        ] {
            let state = self.fields.get(kind).clone();
            let focused = state.read(cx).focus_handle(cx).is_focused(window);
            if focused && !replace {
                continue;
            }
            let text = self.shown(kind).unwrap_or_default();
            if state.read(cx).value().as_ref() != text.as_str() {
                state.update(cx, |state, cx| state.set_value(text, window, cx));
            }
        }
    }

    fn commit(&mut self, kind: FieldKind, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.fields.get(kind).read(cx).value().to_string();
        let text = text.trim().to_string();
        if kind == FieldKind::PresetName {
            self.save_preset(text, false);
            return;
        }
        self.fields_stale = true;
        if self.shown(kind).as_deref() == Some(text.as_str()) {
            return;
        }
        let (parsed, hint) = match (kind, self.selected_node()) {
            (FieldKind::Freq, _) => (fmt::parse_hz(&text), "a frequency such as 440 or 1.5k"),
            (FieldKind::Gain, _) => (fmt::parse_db(&text), "a gain such as 3 or -4.5"),
            (FieldKind::Q, _) => (fmt::parse_q(&text), "a Q such as 0.7 or 4"),
            (_, Some(Node::Balance { .. })) => {
                (fmt::parse_balance(&text), "left 25, right 40 or centre")
            }
            _ => (fmt::parse_db(&text), "a gain such as 3 or -4.5"),
        };
        let Some(value) = parsed else {
            self.say(format!(
                "\u{201c}{text}\u{201d} is not a number. Type {hint}."
            ));
            return;
        };
        let before = self.mark();
        let label = match kind {
            FieldKind::Freq => "changed a frequency",
            FieldKind::Gain => "changed a gain",
            FieldKind::Q => "changed a Q",
            _ => "changed a value",
        };
        let result = match kind {
            FieldKind::Value => self
                .chain
                .set_node_value(self.selected, value, &self.catalog),
            FieldKind::Freq => self.chain.set_band_value(
                self.selected,
                self.band,
                Field::Freq,
                value,
                &self.catalog,
            ),
            FieldKind::Gain => self.chain.set_band_value(
                self.selected,
                self.band,
                Field::Gain,
                value,
                &self.catalog,
            ),
            _ => {
                self.chain
                    .set_band_value(self.selected, self.band, Field::Q, value, &self.catalog)
            }
        };
        match result {
            Ok(edit) => {
                self.apply([edit]);
                self.record(before, label, false);
            }
            Err(error) => self.failed(error),
        }
        let _ = window;
    }

    // --- presets, devices, menus ---

    pub(crate) fn toggle_menu(&mut self, menu: Menu) {
        self.menu = if self.menu == Some(menu) {
            None
        } else {
            Some(menu)
        };
    }

    pub(crate) fn close_menu(&mut self) {
        self.menu = None;
    }

    pub(crate) fn choose_device(&mut self, id: Option<String>) {
        self.menu = None;
        if self.compare.take().is_some() {
            self.say("A/B ended: another device has its own settings.");
        }
        self.forget_history();
        self.link.send(Command::SelectDevice(id));
    }

    pub(crate) fn apply_preset(&mut self, name: String) {
        self.menu = None;
        self.say(format!("Applied the preset {name}"));
        self.keep_compare_on_load = self.compare.is_some();
        // The tray applies it and the chain comes back whole: that is when the step is known.
        self.on_load = OnLoad::Step(self.mark(), format!("applied the preset {name}"));
        self.link.send(Command::ApplyPreset(name));
    }

    pub(crate) fn save_preset(&mut self, name: String, force: bool) {
        if name.is_empty() {
            self.say("Give the preset a name first.");
            return;
        }
        self.menu = None;
        self.pending_preset = Some(name.clone());
        self.keep_compare_on_load = self.compare.is_some();
        self.on_load = OnLoad::Keep;
        self.link.send(Command::SavePreset { name, force });
    }

    // --- A/B ---

    pub(crate) fn comparing(&self) -> Option<&Compare> {
        self.compare.as_ref()
    }

    pub(crate) fn start_compare(&mut self) {
        self.menu = None;
        self.compare = Some(Compare::start(&self.chain));
    }

    /// Ends A/B and keeps the variant that is heard.
    pub(crate) fn end_compare(&mut self) {
        self.compare = None;
    }

    /// Ends A/B and goes back to A, the chain as it was when A/B started (plus what was edited
    /// in A since).
    pub(crate) fn cancel_compare(&mut self) {
        self.select_slot(Slot::A);
        self.compare = None;
    }

    pub(crate) fn select_slot(&mut self, slot: Slot) {
        let Some(compare) = self.compare.as_mut() else {
            return;
        };
        if compare.select(slot, &mut self.chain) {
            // Each variant has its own history (D-86).
            std::mem::swap(&mut self.history, &mut compare.history);
            self.switched();
        }
    }

    /// The heard variant changed: it goes to the engine whole, and the screens follow it.
    fn switched(&mut self) {
        self.push();
        self.keep_selection();
        self.fields_replace = true;
        self.fields_stale = true;
    }

    /// B minus A in dB, as estimated for the stream.
    pub(crate) fn b_minus_a_db(&self) -> Option<f32> {
        self.compare
            .as_ref()
            .map(|compare| compare.b_minus_a_db(&self.chain, self.sample_rate()))
    }

    pub(crate) fn run_notice_action(&mut self, action: NoticeAction) {
        self.notice = None;
        match action {
            NoticeAction::ReplacePreset(name) => {
                let name = self.pending_preset.clone().unwrap_or(name);
                self.save_preset(name, true);
            }
        }
    }

    pub(crate) fn dismiss_notice(&mut self) {
        self.notice = None;
    }
}
