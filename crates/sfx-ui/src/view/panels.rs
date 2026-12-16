//! The screens: header, signal path, and the editor of the selected effect.

use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render,
    ScrollEvent, StatefulInteractiveElement, Styled, Window, canvas, deferred, div, px,
};
use gpui_component::input::{Input, InputState};
use gpui_component::tooltip::Tooltip;
use sfx_engine::Node;
use sfx_ipc::protocol::EngineState;
use sfx_ui::chain::{Field, band_kind, get, node_kind};
use sfx_ui::compare::{EQUAL_LOUDNESS_DB, Slot};
use sfx_ui::cost::{Level, level_of, millis_text, percent_text};
use sfx_ui::fmt;

use super::paint::{PlotScene, SpectrumScene, paint_plot, paint_spectrum};
use super::{Conn, DraggedNode, Menu, RedoEdit, SfxView, UndoEdit, UseA, UseB};
use crate::theme::{TEXT_FONT, Tokens, glyph, tabular};
use crate::widgets::{
    button, faded, icon, icon_button, menu_item, menu_panel, meter_bar, number, primary_button,
};

const RAIL_WIDTH: f32 = 300.0;
const EFFECT_ROW: f32 = 56.0;
const IO_ROW: f32 = 76.0;
const ADD_ROW: f32 = 48.0;
const LINE_X: f32 = 17.0;
const SPECTRUM_HEIGHT: f32 = 104.0;

impl SfxView {
    /// A handler that runs `f` and asks for a new frame.
    fn on<E: 'static>(
        cx: &mut Context<Self>,
        f: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&E, &mut Window, &mut App) + 'static {
        cx.listener(move |this, _: &E, window, cx| {
            f(this, window, cx);
            cx.notify();
        })
    }

    /// Undo and redo, greyed out when there is nothing to go back or forward to.
    fn history_buttons(&self, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let one = |id: &'static str, glyph: &'static str, tip: String, enabled: bool| {
            let hover = t.hover;
            div()
                .id(id)
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.0))
                .flex_none()
                .rounded(px(8.0))
                .when(enabled, |d| {
                    d.cursor_pointer().hover(move |style| style.bg(hover))
                })
                .child(icon(glyph, 14.0, if enabled { t.text } else { t.faint }))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        };
        let undo = self.undo_label().map(str::to_string);
        let redo = self.redo_label().map(str::to_string);
        let mut undo_button = one(
            "undo",
            glyph::UNDO,
            undo.as_ref().map_or_else(
                || "Nothing to undo".to_string(),
                |label| format!("Undo: {label} (Ctrl+Z)"),
            ),
            undo.is_some(),
        );
        if undo.is_some() {
            undo_button = undo_button.on_click(Self::on(cx, |this, _, _| this.undo()));
        }
        let mut redo_button = one(
            "redo",
            glyph::REDO,
            redo.as_ref().map_or_else(
                || "Nothing to redo".to_string(),
                |label| format!("Redo: {label} (Ctrl+Y)"),
            ),
            redo.is_some(),
        );
        if redo.is_some() {
            redo_button = redo_button.on_click(Self::on(cx, |this, _, _| this.redo()));
        }
        div()
            .flex()
            .items_center()
            .child(undo_button)
            .child(redo_button)
    }

    fn header(&self, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let online = self.conn == Conn::Online;
        let device_open = self.menu == Some(Menu::Device);
        let preset_open = matches!(self.menu, Some(Menu::Preset | Menu::SaveAs));
        let current_preset = self
            .presets
            .iter()
            .find(|p| p.current)
            .map(|p| p.name.clone());

        let device_menu = device_open.then(|| {
            let wanted = self.device.clone().or_else(|| {
                self.devices
                    .iter()
                    .find(|d| d.is_default)
                    .map(|d| d.id.clone())
            });
            let mut panel = menu_panel(t, 320.0).absolute().top(px(40.0)).right(px(0.0));
            for (i, device) in self.devices.iter().enumerate() {
                let id = device.id.clone();
                panel = panel.child(
                    menu_item(
                        ("device", i),
                        device.name.clone(),
                        Some(&device.id) == wanted.as_ref(),
                        true,
                        t,
                    )
                    .when(device.is_default, |row| {
                        row.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(t.faint)
                                .child("Default"),
                        )
                    })
                    .on_click(Self::on(cx, move |this, _, _| {
                        this.choose_device(Some(id.clone()));
                    })),
                );
            }
            deferred(panel).with_priority(2)
        });

        let preset_menu = preset_open.then(|| {
            let mut panel = menu_panel(t, 280.0).absolute().top(px(40.0)).right(px(0.0));
            if self.menu == Some(Menu::SaveAs) {
                panel = panel
                    .p(px(12.0))
                    .gap(px(10.0))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Save as a preset"),
                    )
                    .child(text_box(t, &self.fields.preset_name, "", 254.0))
                    .child(div().flex().justify_end().child(
                        primary_button("save-preset", "Save", t).on_click(Self::on(
                            cx,
                            |this, _, cx| {
                                let name = this.fields.preset_name.read(cx).value().to_string();
                                this.save_preset(name.trim().to_string(), false);
                            },
                        )),
                    ));
            } else {
                for (i, preset) in self.presets.iter().enumerate() {
                    let name = preset.name.clone();
                    let label = if preset.ok {
                        preset.name.clone()
                    } else {
                        format!("{} (cannot be read)", preset.name)
                    };
                    let mut row = menu_item(("preset", i), label, preset.current, preset.ok, t);
                    if preset.ok {
                        row = row.on_click(Self::on(cx, move |this, _, _| {
                            this.apply_preset(name.clone());
                        }));
                    }
                    panel = panel.child(row);
                }
                if self.presets.is_empty() {
                    panel = panel.child(
                        div()
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_color(t.muted)
                            .child("No presets yet"),
                    );
                }
                panel = panel.child(div().h(px(1.0)).my(px(4.0)).bg(t.line)).child(
                    menu_item("save-as", "Save this sound as a preset", false, true, t).on_click(
                        Self::on(cx, |this, window, cx| {
                            this.menu = Some(Menu::SaveAs);
                            this.fields.preset_name.update(cx, |state, cx| {
                                state.set_value("", window, cx);
                                state.focus(window, cx);
                            });
                        }),
                    ),
                );
            }
            deferred(panel).with_priority(2)
        });

        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(56.0))
            .px(px(20.0))
            .bg(t.window)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .text_size(px(15.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("System Audio FX"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(self.engine_chip(t))
                    .children(online.then(|| self.history_buttons(t, cx)))
                    .child(
                        div()
                            .relative()
                            .child(
                                button("device", self.device_name(), t)
                                    .max_w(px(280.0))
                                    .child(icon(glyph::CHEVRON_DOWN, 10.0, t.muted))
                                    .on_click(Self::on(cx, |this, _, _| {
                                        this.toggle_menu(Menu::Device);
                                    })),
                            )
                            .children(device_menu),
                    )
                    .child(
                        div()
                            .relative()
                            .child(
                                button(
                                    "preset",
                                    current_preset.unwrap_or_else(|| "Presets".to_string()),
                                    t,
                                )
                                .child(icon(glyph::CHEVRON_DOWN, 10.0, t.muted))
                                .on_click(Self::on(
                                    cx,
                                    |this, _, _| {
                                        this.toggle_menu(Menu::Preset);
                                    },
                                )),
                            )
                            .children(preset_menu),
                    )
                    .when(
                        self.conn == Conn::Online && self.comparing().is_none(),
                        |row| {
                            row.child(
                                button("compare", "A/B", t)
                                    .on_click(Self::on(cx, |this, _, _| this.start_compare())),
                            )
                        },
                    ),
            )
    }

    /// Under the header while A/B is on: which variant is heard, and how their levels differ.
    fn compare_strip(&self, t: Tokens, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let compare = self.comparing()?;
        let heard = compare.active();
        let mut slot = |slot: Slot| {
            let on = slot == heard;
            div()
                .id(("slot", usize::from(slot == Slot::B)))
                .flex()
                .items_center()
                .justify_center()
                .w(px(48.0))
                .h(px(30.0))
                .rounded(px(7.0))
                .font_weight(FontWeight::SEMIBOLD)
                .cursor_pointer()
                .when(on, |d| d.bg(t.accent).text_color(t.on_accent))
                .when(!on, |d| {
                    let hover = t.hover;
                    d.text_color(t.muted).hover(move |style| style.bg(hover))
                })
                .child(slot.letter())
                .on_click(Self::on(cx, move |this, _, _| this.select_slot(slot)))
        };
        let (level, loud) = match self.b_minus_a_db() {
            Some(diff) if diff.abs() >= EQUAL_LOUDNESS_DB => {
                let (louder, other) = if diff > 0.0 { ("B", "A") } else { ("A", "B") };
                (
                    format!("{louder} is {:.1} dB louder than {other}", diff.abs()),
                    true,
                )
            }
            _ => ("A and B are about equally loud".to_string(), false),
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(16.0))
                .px(px(20.0))
                .py(px(8.0))
                .bg(t.rail)
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex()
                        .gap(px(2.0))
                        .p(px(2.0))
                        .rounded(px(9.0))
                        .bg(t.raised)
                        .border_1()
                        .border_color(t.line)
                        .child(slot(Slot::A))
                        .child(slot(Slot::B)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(div().size(px(8.0)).flex_none().rounded_full().bg(if loud {
                            t.meter_mid
                        } else {
                            t.meter_low
                        }))
                        .child(div().child(level))
                        .when(loud, |row| {
                            row.child(div().text_color(t.muted).child(
                                "Louder tends to sound better. Match the level to compare fairly.",
                            ))
                        }),
                )
                .child(div().text_color(t.faint).child("Ctrl+1 / Ctrl+2"))
                .child(
                    button("compare-cancel", "Cancel", t)
                        .on_click(Self::on(cx, |this, _, _| this.cancel_compare())),
                )
                .child(
                    button("compare-done", "Done", t)
                        .on_click(Self::on(cx, |this, _, _| this.end_compare())),
                ),
        )
    }

    fn engine_chip(&self, t: Tokens) -> AnyElement {
        let (colour, text) = match (&self.conn, self.engine_state()) {
            (Conn::Online, Some(EngineState::Active)) => (t.meter_low, "Processing"),
            (Conn::Online, Some(EngineState::Bypass)) => (t.meter_mid, "Bypassed"),
            (Conn::Online, Some(EngineState::Faulted)) => (t.meter_high, "Passing audio through"),
            (Conn::Online, Some(EngineState::Stopped)) => (t.faint, "Stopped"),
            (Conn::Online, Some(EngineState::NotRunning)) => (t.faint, "Waiting for audio"),
            _ => return div().into_any_element(),
        };
        let status = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.0))
            .child(div().size(px(8.0)).rounded_full().bg(colour))
            .child(text);
        div()
            .flex()
            .flex_col()
            .items_end()
            .text_color(t.muted)
            .child(status)
            .children(self.cost_line(t))
            .into_any_element()
    }

    /// The small line under the status: what the chain costs and delays (D-85). Nothing while
    /// the engine gives no recent figures.
    fn cost_line(&self, t: Tokens) -> Option<impl IntoElement> {
        let now = Instant::now();
        let percent = self.cost.total_percent(now)?;
        let (worst, budget) = self.cost.worst_and_budget_ms(now)?;
        let delay = self.cost.latency_ms(now, self.sample_rate())?;
        let colour = |level| match level {
            Level::Fine => t.faint,
            Level::Warn => t.meter_mid,
            Level::High => t.meter_high,
        };
        let peak = if budget > 0.0 && worst >= budget {
            t.meter_high
        } else {
            t.faint
        };
        Some(
            div()
                .flex()
                .gap(px(6.0))
                .text_size(px(11.5))
                .text_color(t.faint)
                .child(
                    div()
                        .text_color(colour(level_of(percent)))
                        .child(format!("{} CPU", percent_text(percent))),
                )
                .child("\u{b7}")
                .child(div().text_color(peak).child(format!(
                    "peak {} of {} ms",
                    millis_text(worst),
                    millis_text(budget)
                )))
                .child("\u{b7}")
                .child(format!("delay {} ms", millis_text(delay))),
        )
    }

    // --- the signal path ---

    fn rail(&self, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let nodes = self.chain.nodes().to_vec();
        let add_open = self.menu == Some(Menu::AddEffect);

        let mut rows = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            rows.push(self.effect_row(i, node, t, cx).into_any_element());
        }

        let add_menu = add_open.then(|| {
            let mut panel = menu_panel(t, 240.0).absolute().top(px(40.0)).left(px(0.0));
            for (i, kind) in self.catalog.types().iter().enumerate() {
                let id = kind.kind.clone();
                panel = panel.child(
                    menu_item(("add", i), kind.name.clone(), false, true, t)
                        .on_click(Self::on(cx, move |this, _, _| this.add_effect(&id))),
                );
            }
            deferred(panel).with_priority(2)
        });
        let hover = t.hover;
        let add_row = div()
            .flex()
            .flex_none()
            .h(px(ADD_ROW))
            .child(path_cell(t, ADD_ROW, Line::Full, Dot::Plus, false, true))
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id("add-effect")
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .h(px(32.0))
                            .px(px(10.0))
                            .rounded(px(8.0))
                            .text_color(t.muted)
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .child("Add effect")
                            .on_click(Self::on(cx, |this, _, _| {
                                this.toggle_menu(Menu::AddEffect);
                            })),
                    )
                    .children(add_menu),
            );

        let levels_in = self.meter_in.levels(now);
        let peaks_in = self.meter_in.peaks(now);
        let levels_out = self.meter_out.levels(now);
        let peaks_out = self.meter_out.peaks(now);

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(RAIL_WIDTH))
            .h_full()
            .bg(t.rail)
            .border_r_1()
            .border_color(t.line)
            .child(io_row("Input", &levels_in, &peaks_in, Line::Below, t))
            .child(
                div()
                    .id("effects")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .children(rows)
                    .child(add_row),
            )
            .child(io_row("Output", &levels_out, &peaks_out, Line::Above, t))
    }

    fn effect_row(
        &self,
        i: usize,
        node: &Node,
        t: Tokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = i == self.selected;
        let bypassed = node.bypassed();
        let name = self
            .catalog
            .effect(node_kind(node))
            .map_or_else(|| node_kind(node).to_string(), |e| e.name.clone());
        let summary = fmt::node_summary(node);
        let dragged = DraggedNode {
            index: i,
            label: name.clone(),
        };
        let group = format!("row-{i}");
        let hover = t.hover;
        let accent = t.accent;

        let body = div()
            .id(("effect", i))
            .group(group.clone())
            .flex()
            .flex_1()
            .items_center()
            .gap(px(8.0))
            .h(px(EFFECT_ROW - 8.0))
            .my(px(4.0))
            .mr(px(10.0))
            .pl(px(8.0))
            .pr(px(4.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(if selected {
                faded(accent, 0.55)
            } else {
                faded(accent, 0.0)
            })
            .when(selected, |row| row.bg(t.raised))
            .when(!selected, |row| row.hover(move |style| style.bg(hover)))
            .cursor_pointer()
            .on_click(Self::on(cx, move |this, _, _| this.select(i)))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedNode>(move |style, _, _, _| style.bg(faded(accent, 0.12)))
            .on_drop(cx.listener(move |this, dragged: &DraggedNode, _, cx| {
                this.move_node(dragged.index, i);
                cx.notify();
            }))
            .child(grip(t))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if bypassed { t.muted } else { t.text })
                            .child(name),
                    )
                    .child(number(summary).text_size(px(12.0)).text_color(if bypassed {
                        t.faint
                    } else {
                        t.muted
                    })),
            )
            .child(self.node_cost(i, bypassed, t))
            .child(
                icon_button(
                    ("bypass", i),
                    glyph::POWER,
                    t,
                    if bypassed { t.faint } else { t.text },
                )
                .on_click(Self::on(cx, move |this, _, _| this.toggle_bypass(i))),
            )
            .child(
                icon_button(("remove", i), glyph::CLOSE, t, t.muted)
                    .opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
                    .on_click(Self::on(cx, move |this, _, _| this.remove_node(i))),
            );

        div()
            .flex()
            .flex_none()
            .h(px(EFFECT_ROW))
            .child(path_cell(
                t,
                EFFECT_ROW,
                Line::Full,
                Dot::Node,
                selected,
                bypassed,
            ))
            .child(body)
    }

    /// The share of one core this effect takes, at the right of its row.
    fn node_cost(&self, node: usize, bypassed: bool, t: Tokens) -> impl IntoElement {
        let percent = (!bypassed)
            .then(|| self.cost.node_percent(node, Instant::now()))
            .flatten();
        let (text, colour) = match percent {
            Some(percent) => (
                percent_text(percent),
                match level_of(percent) {
                    Level::Fine => t.faint,
                    Level::Warn => t.meter_mid,
                    Level::High => t.meter_high,
                },
            ),
            None => ("\u{2014}".to_string(), t.faint),
        };
        number(text)
            .flex_none()
            .w(px(52.0))
            .flex()
            .justify_end()
            .text_size(px(11.5))
            .text_color(colour)
    }

    // --- the editor ---

    fn editor(&self, t: Tokens, cx: &mut Context<Self>) -> AnyElement {
        match &self.conn {
            Conn::Connecting => {
                return message(t, "Connecting", "Looking for the tray.", None).into_any_element();
            }
            Conn::Offline(reason) => {
                return message(
                    t,
                    "Cannot reach the tray",
                    "System Audio FX runs from the tray icon. Start it and this window connects by itself.",
                    Some(reason.clone()),
                )
                .into_any_element();
            }
            Conn::Online => {}
        }
        let Some(node) = self.selected_node().cloned() else {
            return self.empty_chain(t, cx).into_any_element();
        };
        let kind = node_kind(&node);
        let title = self
            .catalog
            .effect(kind)
            .map_or_else(|| kind.to_string(), |e| e.name.clone());
        let help = match kind {
            "eq" => {
                "Drag a point to shape the sound. Double-click empty space to add one. Scroll over a point to change its width."
            }
            "preamp" => "Raises or lowers the level of everything after it.",
            _ => "Shifts the sound toward the left or the right speaker.",
        };
        let index = self.selected;
        let bypassed = node.bypassed();

        let head = div()
            .flex()
            .flex_none()
            .items_start()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(22.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(div().text_color(t.muted).max_w(px(560.0)).child(help)),
            )
            .when(bypassed, |row| {
                row.child(
                    button("turn-on", "Turn on", t)
                        .on_click(Self::on(cx, move |this, _, _| this.toggle_bypass(index))),
                )
            });

        let body = match kind {
            "eq" => self.eq_editor(&node, t, cx).into_any_element(),
            _ => self.value_editor(kind, t, cx).into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .gap(px(20.0))
            .p(px(28.0))
            .bg(t.panel)
            .child(head)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(bypassed, |b| b.opacity(0.55))
                    .child(body),
            )
            .child(self.spectrum_panel(t, cx))
            .into_any_element()
    }

    /// Before and after of the whole chain (D-83), under the editor of every effect. It has the
    /// editor's width, so on the EQ it lines up in frequency with the curve above.
    fn spectrum_panel(&self, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let hover = t.hover;
        let now = Instant::now();
        let outdated = self.spectrum_seen && !self.spectrum.available();
        let waiting = self.spectrum.waiting(now);
        let swatch = |colour, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_color(t.muted)
                .child(div().size(px(8.0)).rounded_full().bg(colour))
                .child(label)
        };
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(16.0))
            .child(div().font_weight(FontWeight::SEMIBOLD).child("Spectrum"))
            .child(div().text_color(t.muted).child("whole chain"))
            .child(div().flex_1())
            .when(self.spectrum_on, |row| {
                row.child(swatch(t.muted, "Before"))
                    .child(swatch(t.accent, "After"))
            })
            .child(
                div()
                    .id("spectrum-toggle")
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .text_color(t.muted)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .child(if self.spectrum_on { "Hide" } else { "Show" })
                    .on_click(Self::on(cx, |this, _, _| this.toggle_spectrum())),
            );

        let body = self.spectrum_on.then(|| {
            let scene = SpectrumScene {
                band_hz: (0..self.spectrum.input(now).len())
                    .map(|band| self.spectrum.band_hz(band))
                    .collect(),
                input: if waiting || outdated {
                    Vec::new()
                } else {
                    self.spectrum.input(now)
                },
                output: if waiting || outdated {
                    Vec::new()
                } else {
                    self.spectrum.output(now)
                },
                tokens: t,
            };
            let note = if outdated {
                Some("Update the audio engine to see the spectrum.")
            } else if waiting {
                Some("Waiting for audio")
            } else {
                None
            };
            div()
                .relative()
                .flex_none()
                .h(px(SPECTRUM_HEIGHT))
                .rounded(px(12.0))
                .overflow_hidden()
                .bg(t.plot)
                .border_1()
                .border_color(t.line)
                .child(
                    canvas(
                        |bounds, _, _| bounds,
                        move |_, bounds, window, _| paint_spectrum(bounds, &scene, window),
                    )
                    .absolute()
                    .size_full(),
                )
                .children(note.map(|text| {
                    div()
                        .absolute()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(t.faint)
                        .child(text)
                }))
        });

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.0))
            .child(header)
            .children(body)
    }

    fn empty_chain(&self, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let mut buttons = div().flex().gap(px(10.0)).mt(px(8.0));
        for (i, kind) in self.catalog.types().iter().enumerate() {
            let id = kind.kind.clone();
            let label = format!("Add {}", kind.name.to_lowercase());
            let on = Self::on(cx, move |this, _, _| this.add_effect(&id));
            buttons = buttons.child(if i == 0 {
                primary_button(("first", i), label, t)
                    .on_click(on)
                    .into_any_element()
            } else {
                button(("first", i), label, t)
                    .on_click(on)
                    .into_any_element()
            });
        }
        message(
            t,
            "No effects yet",
            "Add one to start shaping the sound. Everything you change is heard right away.",
            None,
        )
        .child(buttons)
    }

    fn eq_editor(&self, node: &Node, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let axes = self.axes();
        let scene = PlotScene {
            node: Some(node.clone()),
            sample_rate: self.sample_rate(),
            selected_band: self.band,
            dragged_band: self.dragged_band(),
            bypassed: node.bypassed(),
            tokens: t,
        };
        let view = cx.entity();

        let mut plot = div()
            .id("plot")
            .relative()
            .flex_1()
            .min_h(px(130.0))
            .rounded(px(12.0))
            .overflow_hidden()
            .bg(t.plot)
            .border_1()
            .border_color(t.line)
            .cursor_crosshair()
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _, cx: &mut App| {
                        view.update(cx, |this, cx| {
                            if this.set_plot_bounds(bounds) {
                                cx.notify();
                            }
                        });
                        bounds
                    },
                    move |_, bounds, window, _| paint_plot(bounds, &scene, window),
                )
                .absolute()
                .size_full(),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.plot_down(event.position, event.click_count);
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, window, cx| {
                let delta = f32::from(event.delta.pixel_delta(window.line_height()).y);
                this.scroll_q(event.position, delta);
                cx.notify();
            }));

        for hz in [
            50.0_f32, 100.0, 200.0, 500.0, 1_000.0, 2_000.0, 5_000.0, 10_000.0,
        ] {
            let text = if hz >= 1_000.0 {
                format!("{}k", hz / 1_000.0)
            } else {
                format!("{hz}")
            };
            plot = plot.child(
                div()
                    .absolute()
                    .left(px(axes.x_of(hz) + 4.0))
                    .bottom(px(4.0))
                    .text_size(px(11.0))
                    .text_color(t.faint)
                    .child(text),
            );
        }
        for db in [-12.0_f32, -6.0, 6.0, 12.0] {
            plot = plot.child(
                div()
                    .absolute()
                    .left(px(6.0))
                    .top(px(axes.y_of(db) - 15.0))
                    .text_size(px(11.0))
                    .text_color(t.faint)
                    .child(axis_db(db)),
            );
        }

        let Node::Eq { bands, .. } = node else {
            return div();
        };
        let hover = t.hover;
        let accent = t.accent;
        let mut pills = div().flex().flex_wrap().items_center().gap(px(8.0));
        for (i, band) in bands.iter().enumerate() {
            let selected = i == self.band;
            let label = get(band, Field::Freq).map_or_else(String::new, fmt::hz);
            pills = pills.child(
                div()
                    .id(("band", i))
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(12.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if selected { accent } else { t.line })
                    .when(selected, |pill| pill.bg(faded(accent, 0.12)))
                    .when(!selected, |pill| pill.hover(move |style| style.bg(hover)))
                    .cursor_pointer()
                    .child(number(label))
                    .on_click(Self::on(cx, move |this, _, _| this.select_band(i))),
            );
        }
        pills = pills.child(
            div()
                .id("add-band")
                .flex()
                .items_center()
                .gap(px(4.0))
                .h(px(28.0))
                .px(px(10.0))
                .rounded_full()
                .text_color(t.muted)
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .child(icon(glyph::ADD, 12.0, t.muted))
                .child("Add band")
                .on_click(Self::on(cx, |this, _, _| this.add_band())),
        );

        let inspector = bands.get(self.band).map(|band| {
            let kind = band_kind(band);
            let kind_name = self
                .catalog
                .band_type(kind)
                .map_or_else(|| kind.to_string(), |b| b.name.clone());
            let menu = (self.menu == Some(Menu::BandKind)).then(|| {
                let mut panel = menu_panel(t, 200.0)
                    .absolute()
                    .bottom(px(40.0))
                    .left(px(0.0));
                let options = self
                    .catalog
                    .effect("eq")
                    .map(|e| e.band_types.clone())
                    .unwrap_or_default();
                for (i, option) in options.into_iter().enumerate() {
                    let id = option.kind.clone();
                    panel = panel.child(
                        menu_item(
                            ("kind", i),
                            option.name.clone(),
                            option.kind == kind,
                            true,
                            t,
                        )
                        .on_click(Self::on(cx, move |this, _, _| this.change_band_kind(&id))),
                    );
                }
                deferred(panel).with_priority(2)
            });
            div()
                .flex()
                .flex_none()
                .items_end()
                .gap(px(16.0))
                .child(labelled(
                    t,
                    "Type",
                    div()
                        .relative()
                        .child(
                            button("band-kind", kind_name, t)
                                .w(px(150.0))
                                .justify_between()
                                .child(icon(glyph::CHEVRON_DOWN, 10.0, t.muted))
                                .on_click(Self::on(cx, |this, _, _| {
                                    this.toggle_menu(Menu::BandKind);
                                })),
                        )
                        .children(menu),
                ))
                .child(labelled(
                    t,
                    "Frequency",
                    text_box(t, &self.fields.freq, "Hz", 110.0),
                ))
                .when(get(band, Field::Gain).is_some(), |row| {
                    row.child(labelled(
                        t,
                        "Gain",
                        text_box(t, &self.fields.gain, "dB", 100.0),
                    ))
                })
                .when(get(band, Field::Q).is_some(), |row| {
                    row.child(labelled(t, "Q", text_box(t, &self.fields.q, "", 90.0)))
                })
                .child(div().flex_1())
                .child(
                    div()
                        .id("remove-band")
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .h(px(34.0))
                        .px(px(10.0))
                        .rounded(px(8.0))
                        .text_color(t.muted)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .child(icon(glyph::DELETE, 14.0, t.muted))
                        .child("Remove band")
                        .on_click(Self::on(cx, |this, _, _| this.remove_band())),
                )
        });

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(14.0))
            .child(plot)
            .child(pills)
            .children(inspector)
    }

    fn value_editor(&self, kind: &str, t: Tokens, cx: &mut Context<Self>) -> impl IntoElement {
        let (min, max) = self.value_range().unwrap_or((-1.0, 1.0));
        let value = self.node_value().unwrap_or(0.0);
        let balance = kind == "balance";
        let readout = if balance {
            fmt::balance(value)
        } else {
            format!("{} dB", fmt::db(value))
        };
        let across = |v: f32| ((v - min) / (max - min)).clamp(0.0, 1.0);
        let thumb = across(value);
        let zero = across(0.0);
        let (from, to) = if thumb < zero {
            (thumb, zero)
        } else {
            (zero, thumb)
        };
        let view = cx.entity();
        let (min_text, max_text) = if balance {
            ("Left".to_string(), "Right".to_string())
        } else {
            (
                format!("{} dB", fmt::db(min)),
                format!("{} dB", fmt::db(max)),
            )
        };

        let track = div()
            .id("fader")
            .relative()
            .w_full()
            .h(px(44.0))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds: Bounds<Pixels>, _, cx: &mut App| {
                        view.update(cx, |this, _| this.set_fader_bounds(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(19.0))
                    .left(px(0.0))
                    .w_full()
                    .h(px(6.0))
                    .rounded_full()
                    .bg(t.raised)
                    .border_1()
                    .border_color(t.line),
            )
            .child(
                div()
                    .absolute()
                    .top(px(19.0))
                    .left(gpui::relative(from))
                    .w(gpui::relative(to - from))
                    .h(px(6.0))
                    .rounded_full()
                    .bg(t.accent),
            )
            .child(
                div()
                    .absolute()
                    .top(px(10.0))
                    .left(gpui::relative(zero))
                    .w(px(2.0))
                    .h(px(24.0))
                    .bg(t.zero),
            )
            .child(
                div()
                    .absolute()
                    .top(px(10.0))
                    .left(gpui::relative(thumb))
                    .ml(px(-12.0))
                    .size(px(24.0))
                    .rounded_full()
                    .bg(t.accent)
                    .border_2()
                    .border_color(t.panel),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.fader_down(event.position, event.click_count);
                    cx.notify();
                }),
            );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(28.0))
            .child(
                number(readout)
                    .text_size(px(56.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .line_height(px(64.0)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(640.0))
                    .gap(px(4.0))
                    .child(track)
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(12.0))
                            .text_color(t.faint)
                            .child(number(min_text))
                            .child(number(max_text)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_end()
                    .gap(px(12.0))
                    .child(labelled(
                        t,
                        if balance { "Balance" } else { "Gain" },
                        text_box(
                            t,
                            &self.fields.value,
                            if balance { "" } else { "dB" },
                            150.0,
                        ),
                    ))
                    .child(
                        button("reset-value", "Reset", t)
                            .on_click(Self::on(cx, |this, _, _| this.reset_value())),
                    ),
            )
    }

    fn notice(&self, t: Tokens, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let notice = self.notice.as_ref()?;
        let action = notice.action.clone();
        Some(
            div()
                .absolute()
                .bottom(px(20.0))
                .left(px(RAIL_WIDTH))
                .right(px(0.0))
                .flex()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(14.0))
                        .max_w(px(560.0))
                        .py(px(8.0))
                        .pl(px(16.0))
                        .pr(px(8.0))
                        .rounded(px(10.0))
                        .bg(t.raised)
                        .border_1()
                        .border_color(t.line)
                        .shadow_lg()
                        .child(div().flex_1().child(notice.text.clone()))
                        .children(action.map(|(label, action)| {
                            button("notice-action", label, t).on_click(Self::on(
                                cx,
                                move |this, _, _| {
                                    this.run_notice_action(action.clone());
                                },
                            ))
                        }))
                        .child(
                            icon_button("notice-close", glyph::CLOSE, t, t.muted)
                                .on_click(Self::on(cx, |this, _, _| this.dismiss_notice())),
                        ),
                ),
        )
    }
}

impl Render for SfxView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.tokens();
        let online = self.conn == Conn::Online;
        let backdrop = self.menu.is_some().then(|| {
            deferred(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.close_menu();
                            cx.notify();
                        }),
                    ),
            )
            .with_priority(1)
        });

        div()
            .relative()
            .size_full()
            .track_focus(&self.focus)
            .key_context(super::WINDOW_CONTEXT)
            .flex()
            .flex_col()
            .bg(t.window)
            .text_color(t.text)
            .font_family(TEXT_FONT)
            .text_size(px(13.5))
            .font_features(tabular())
            .on_action(cx.listener(|this, _: &UseA, _, cx| {
                this.select_slot(Slot::A);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &UseB, _, cx| {
                this.select_slot(Slot::B);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &UndoEdit, _, cx| {
                this.undo();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &RedoEdit, _, cx| {
                this.redo();
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.dragging() {
                    this.drag_to(event.position);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.drag_ended() {
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.drag_ended() {
                        cx.notify();
                    }
                }),
            )
            .child(self.header(t, cx))
            .children(self.compare_strip(t, cx))
            .when(self.engine_outdated(), |page| page.child(outdated_strip(t)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(online, |body| body.child(self.rail(t, cx)))
                    .child(self.editor(t, cx)),
            )
            .children(self.notice(t, cx))
            .children(backdrop)
    }
}

// --- parts used above ---

/// Said while the engine in Windows is older than this window: edits it cannot read are ignored.
fn outdated_strip(t: Tokens) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.0))
        .px(px(20.0))
        .py(px(10.0))
        .bg(faded(t.meter_mid, 0.16))
        .border_b_1()
        .border_color(faded(t.meter_mid, 0.5))
        .child(div().size(px(8.0)).flex_none().rounded_full().bg(t.meter_mid))
        .child(
            div().flex_1().min_w(px(0.0)).child(
                "The audio engine installed in Windows is older than this window, so some changes (such as turning an effect off) are not heard. Update it: run sfx-install-service update as administrator.",
            ),
        )
}

/// The label of a gain line on the plot: whole numbers, a real minus.
fn axis_db(db: f32) -> String {
    let sign = if db < 0.0 { "\u{2212}" } else { "+" };
    format!("{sign}{}", db.abs())
}

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Full,
    Above,
    Below,
}

#[derive(Clone, Copy, PartialEq)]
enum Dot {
    Node,
    Plus,
    End,
}

/// The left cell of a row of the signal path: the line, and the dot on it.
fn path_cell(
    t: Tokens,
    height: f32,
    line: Line,
    dot: Dot,
    selected: bool,
    hollow: bool,
) -> impl IntoElement {
    let middle = height / 2.0;
    let (top, length) = match line {
        Line::Full => (0.0, height),
        Line::Above => (0.0, middle),
        Line::Below => (middle, height - middle),
    };
    let (size, colour) = match dot {
        Dot::End => (10.0, t.muted),
        Dot::Plus => (8.0, t.faint),
        Dot::Node if selected => (12.0, t.accent),
        Dot::Node => (10.0, t.muted),
    };
    div()
        .relative()
        .flex_none()
        .w(px(36.0))
        .h(px(height))
        .child(
            div()
                .absolute()
                .left(px(LINE_X))
                .top(px(top))
                .w(px(2.0))
                .h(px(length))
                .bg(t.line),
        )
        .child(
            div()
                .absolute()
                .left(px(LINE_X + 1.0 - size / 2.0))
                .top(px(middle - size / 2.0))
                .size(px(size))
                .rounded_full()
                .border_2()
                .border_color(colour)
                .bg(if hollow || dot == Dot::Plus {
                    t.rail
                } else {
                    colour
                }),
        )
}

fn io_row(
    label: &'static str,
    levels: &[f32],
    peaks: &[f32],
    line: Line,
    t: Tokens,
) -> impl IntoElement {
    let mut bars = div().flex().flex_col().gap(px(4.0)).w_full();
    for channel in 0..levels.len().max(2) {
        bars = bars.child(meter_bar(
            levels.get(channel).copied().unwrap_or(0.0),
            peaks.get(channel).copied().unwrap_or(0.0),
            t,
        ));
    }
    div()
        .flex()
        .flex_none()
        .h(px(IO_ROW))
        .child(path_cell(t, IO_ROW, line, Dot::End, false, false))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .justify_center()
                .gap(px(8.0))
                .pr(px(20.0))
                .child(div().text_color(t.muted).child(label))
                .child(bars),
        )
}

fn grip(t: Tokens) -> impl IntoElement {
    let column = move || {
        div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .children((0..3).map(move |_| div().size(px(3.0)).rounded_full().bg(t.faint)))
    };
    div()
        .flex()
        .flex_none()
        .gap(px(3.0))
        .child(column())
        .child(column())
}

fn labelled(t: Tokens, label: &'static str, field: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(div().text_size(px(12.0)).text_color(t.muted).child(label))
        .child(field)
}

fn text_box(
    t: Tokens,
    state: &Entity<InputState>,
    unit: &'static str,
    width: f32,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .w(px(width))
        .h(px(34.0))
        .px(px(10.0))
        .rounded(px(8.0))
        .bg(t.raised)
        .border_1()
        .border_color(t.line)
        .child(
            div()
                .flex_1()
                .child(Input::new(state).appearance(false).bordered(false)),
        )
        .when(!unit.is_empty(), |b| {
            b.child(div().text_color(t.muted).ml(px(6.0)).child(unit))
        })
}

fn message(
    t: Tokens,
    title: &'static str,
    body: &'static str,
    detail: Option<String>,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .items_center()
        .justify_center()
        .gap(px(8.0))
        .p(px(40.0))
        .bg(t.panel)
        .child(
            div()
                .text_size(px(20.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(div().max_w(px(440.0)).text_color(t.muted).child(body))
        .children(detail.map(|d| {
            div()
                .max_w(px(440.0))
                .text_size(px(12.0))
                .text_color(t.faint)
                .child(d)
        }))
}
