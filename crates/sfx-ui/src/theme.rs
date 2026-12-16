//! Colours and type of the window (D-74, D-80). Two sets, one for each Windows theme, with the
//! same single accent: a signal pink on night indigo, a deeper one on lavender paper. Colour
//! carries meaning here: the accent marks what is selected and what you are moving, the meter
//! colours say how loud, and nothing else is coloured.

use gpui::{FontFeatures, Rgba, rgb};
use std::sync::Arc;

pub const TEXT_FONT: &str = "Segoe UI Variable Text";
/// The icon font of Windows 11.
pub const ICON_FONT: &str = "Segoe Fluent Icons";

pub mod glyph {
    pub const ADD: &str = "\u{E710}";
    pub const CLOSE: &str = "\u{E711}";
    pub const CHEVRON_DOWN: &str = "\u{E70D}";
    pub const POWER: &str = "\u{E7E8}";
    pub const DELETE: &str = "\u{E74D}";
    pub const CHECK: &str = "\u{E73E}";
    pub const UNDO: &str = "\u{E7A7}";
    pub const REDO: &str = "\u{E7A6}";
}

/// Digits of one width, so a value does not shake while it is dragged.
pub fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".to_string(), 1)]))
}

#[derive(Clone, Copy, Debug)]
pub struct Tokens {
    /// The window behind everything.
    pub window: Rgba,
    /// The signal path on the left.
    pub rail: Rgba,
    /// The editor.
    pub panel: Rgba,
    /// Controls, and the selected effect.
    pub raised: Rgba,
    pub hover: Rgba,
    /// Hairlines.
    pub line: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub faint: Rgba,
    pub accent: Rgba,
    /// The accent, faint, behind a selection.
    pub accent_soft: Rgba,
    pub on_accent: Rgba,
    pub danger: Rgba,
    pub meter_low: Rgba,
    pub meter_mid: Rgba,
    pub meter_high: Rgba,
    pub meter_back: Rgba,
    pub plot: Rgba,
    pub grid: Rgba,
    pub zero: Rgba,
    pub dark: bool,
}

impl Tokens {
    pub fn new(dark: bool) -> Self {
        if dark { Self::dark() } else { Self::light() }
    }

    fn dark() -> Self {
        Self {
            window: rgb(0x14131f),
            rail: rgb(0x191826),
            panel: rgb(0x1d1b2c),
            raised: rgb(0x282640),
            hover: rgb(0x322f4f),
            line: rgb(0x34314a),
            text: rgb(0xeceaf6),
            muted: rgb(0x9b97b8),
            faint: rgb(0x6e6a8c),
            accent: rgb(0xff5c8a),
            accent_soft: Rgba {
                a: 0.16,
                ..rgb(0xff5c8a)
            },
            on_accent: rgb(0x1a0710),
            danger: rgb(0xff7a7a),
            meter_low: rgb(0x3fd0a0),
            meter_mid: rgb(0xf2c94c),
            meter_high: rgb(0xe5484d),
            meter_back: rgb(0x25233a),
            plot: rgb(0x181726),
            grid: rgb(0x2b2942),
            zero: rgb(0x55527a),
            dark: true,
        }
    }

    fn light() -> Self {
        Self {
            window: rgb(0xf1f0f7),
            rail: rgb(0xe9e7f3),
            panel: rgb(0xfbfaff),
            raised: rgb(0xffffff),
            hover: rgb(0xeeeaf8),
            line: rgb(0xd6d3e6),
            text: rgb(0x1a1830),
            muted: rgb(0x5e5a7c),
            faint: rgb(0x8e8aab),
            accent: rgb(0xe4306a),
            accent_soft: Rgba {
                a: 0.12,
                ..rgb(0xe4306a)
            },
            on_accent: rgb(0xffffff),
            danger: rgb(0xc4262e),
            meter_low: rgb(0x1fa77c),
            meter_mid: rgb(0xd9a400),
            meter_high: rgb(0xd1343a),
            meter_back: rgb(0xdedbed),
            plot: rgb(0xffffff),
            grid: rgb(0xe3e0f0),
            zero: rgb(0xa9a5c8),
            dark: false,
        }
    }

    /// The colour of a bar at `fraction` (0..=1) of the meter: green, then amber from -6 dB,
    /// then red from -1 dB.
    pub fn meter_colour(&self, fraction: f32) -> Rgba {
        if fraction > 0.983 {
            self.meter_high
        } else if fraction > 0.9 {
            self.meter_mid
        } else {
            self.meter_low
        }
    }
}
