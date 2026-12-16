//! The interface window (M6, D-74, D-80): the signal path on the left, the editor of the
//! selected effect on the right. All state and logic are in `view`; the model is the
//! `sfx_ui` library.
//!
//! In release it is a program without a console window; in debug it keeps its console.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod theme;
mod view;
mod widgets;

use gpui::prelude::*;
use gpui::{App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use gpui_component::{Root, Theme};
use gpui_platform::application;
use sfx_ipc::paths::PIPE_NAME;

use theme::Tokens;
use view::SfxView;

/// Lets the stock text field (the typed values) wear the window's colours.
pub fn apply_theme(tokens: Tokens, cx: &mut App) {
    let colors = &mut Theme::global_mut(cx).colors;
    colors.foreground = tokens.text.into();
    colors.muted_foreground = tokens.faint.into();
    colors.caret = tokens.accent.into();
    colors.selection = tokens.accent_soft.into();
    colors.background = tokens.raised.into();
    colors.border = tokens.line.into();
    colors.input = tokens.line.into();
    colors.ring = tokens.accent.into();
}

/// The value after `--name`, for the two options meant for development.
fn option(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}

fn main() {
    // `--pipe` talks to another tray; `--theme` fixes light or dark.
    let pipe = option("--pipe").unwrap_or_else(|| PIPE_NAME.to_string());
    let theme = option("--theme").map(|name| name != "light");
    application().run(move |cx: &mut App| {
        gpui_component::init(cx);
        cx.bind_keys([
            gpui::KeyBinding::new("ctrl-1", view::UseA, None),
            gpui::KeyBinding::new("ctrl-2", view::UseB, None),
            gpui::KeyBinding::new("ctrl-z", view::UndoEdit, Some(view::NOT_TYPING)),
            gpui::KeyBinding::new("ctrl-y", view::RedoEdit, Some(view::NOT_TYPING)),
            gpui::KeyBinding::new("ctrl-shift-z", view::RedoEdit, Some(view::NOT_TYPING)),
        ]);
        apply_theme(Tokens::new(true), cx);
        let bounds = Bounds::centered(None, size(px(1120.0), px(780.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.0), px(660.0))),
                titlebar: Some(TitlebarOptions {
                    title: Some("System Audio FX".into()),
                    ..Default::default()
                }),
                focus: true,
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| SfxView::new(&pipe, theme, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        cx.activate(true);
    });
}
