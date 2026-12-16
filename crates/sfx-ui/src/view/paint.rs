//! The EQ plot, painted on a canvas: grid, the curve the engine would apply, and the handles.

use gpui::{BorderStyle, Bounds, PathBuilder, Pixels, Rgba, Window, point, px, quad, size};
use sfx_engine::Node;
use sfx_ui::plot::{Axes, GRID_DB, GRID_HZ};

use crate::theme::Tokens;
use crate::widgets::faded;

const CURVE_POINTS: usize = 320;
const HANDLE_RADIUS: f32 = 7.0;

pub struct PlotScene {
    pub node: Option<Node>,
    pub sample_rate: u32,
    pub selected_band: usize,
    pub dragged_band: Option<usize>,
    pub bypassed: bool,
    pub tokens: Tokens,
}

pub fn paint_plot(bounds: Bounds<Pixels>, scene: &PlotScene, window: &mut Window) {
    let tokens = scene.tokens;
    let axes = Axes::new(f32::from(bounds.size.width), f32::from(bounds.size.height));
    let origin = bounds.origin;
    let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));

    let line =
        |window: &mut Window, x0: f32, y0: f32, x1: f32, y1: f32, colour: Rgba, width: f32| {
            let mut builder = PathBuilder::stroke(px(width));
            builder.move_to(at(x0, y0));
            builder.line_to(at(x1, y1));
            if let Ok(path) = builder.build() {
                window.paint_path(path, colour);
            }
        };

    for hz in GRID_HZ {
        let x = axes.x_of(hz);
        line(window, x, 0.0, x, axes.height, tokens.grid, 1.0);
    }
    for db in GRID_DB {
        let y = axes.y_of(db);
        line(window, 0.0, y, axes.width, y, tokens.grid, 1.0);
    }
    let zero = axes.y_of(0.0);
    line(window, 0.0, zero, axes.width, zero, tokens.zero, 1.0);

    let Some(node) = scene.node.as_ref() else {
        return;
    };
    let freqs = axes.curve_freqs(CURVE_POINTS);
    let points = axes.curve_points(&freqs, &node.response_db(&freqs, scene.sample_rate));
    let curve = if scene.bypassed {
        tokens.faint
    } else {
        tokens.accent
    };

    let mut fill = PathBuilder::fill();
    fill.move_to(at(0.0, zero));
    for (x, y) in &points {
        fill.line_to(at(*x, *y));
    }
    fill.line_to(at(axes.width, zero));
    fill.close();
    if let Ok(path) = fill.build() {
        window.paint_path(path, faded(curve, 0.14));
    }

    let mut stroke = PathBuilder::stroke(px(2.5));
    for (i, (x, y)) in points.iter().enumerate() {
        if i == 0 {
            stroke.move_to(at(*x, *y));
        } else {
            stroke.line_to(at(*x, *y));
        }
    }
    if let Ok(path) = stroke.build() {
        window.paint_path(path, curve);
    }

    let Node::Eq { bands, .. } = node else {
        return;
    };
    for (i, band) in bands.iter().enumerate() {
        let Some((x, y)) = axes.handle_of(band) else {
            continue;
        };
        let selected = i == scene.selected_band;
        let active = scene.dragged_band == Some(i);
        let radius = if active {
            HANDLE_RADIUS + 2.0
        } else if selected {
            HANDLE_RADIUS + 1.0
        } else {
            HANDLE_RADIUS
        };
        let fill = if active || selected {
            curve
        } else {
            tokens.plot
        };
        let ring = if selected || active {
            tokens.text
        } else {
            curve
        };
        window.paint_quad(quad(
            Bounds {
                origin: at(x - radius, y - radius),
                size: size(px(radius * 2.0), px(radius * 2.0)),
            },
            px(radius),
            fill,
            px(2.5),
            ring,
            BorderStyle::Solid,
        ));
    }
}
