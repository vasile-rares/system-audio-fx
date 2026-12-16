//! The EQ plot's geometry: frequency and gain on a logarithmic frequency axis, in pixels of a
//! plot of a given size. Pure maths, so it is tested without a window.

use sfx_engine::{Band, Node};

use crate::chain::{Field, get};

/// Lowest and highest frequency on the plot, as the engine's EQ accepts them.
pub const MIN_HZ: f32 = 20.0;
pub const MAX_HZ: f32 = 20_000.0;
/// The plot shows `-RANGE_DB..=RANGE_DB`.
pub const RANGE_DB: f32 = 18.0;

/// Where the vertical grid lines and their labels go.
pub const GRID_HZ: [f32; 10] = [
    20.0, 50.0, 100.0, 200.0, 500.0, 1_000.0, 2_000.0, 5_000.0, 10_000.0, 20_000.0,
];
/// Where the horizontal grid lines and their labels go (0 dB is drawn apart).
pub const GRID_DB: [f32; 4] = [-12.0, -6.0, 6.0, 12.0];

/// A plot `width` by `height` pixels, with the origin at the top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Axes {
    pub width: f32,
    pub height: f32,
}

impl Axes {
    pub fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    pub fn x_of(&self, hz: f32) -> f32 {
        (hz / MIN_HZ).ln() / (MAX_HZ / MIN_HZ).ln() * self.width
    }

    /// The frequency at a pixel column, limited to the plot.
    pub fn hz_at(&self, x: f32) -> f32 {
        let fraction = (x / self.width).clamp(0.0, 1.0);
        MIN_HZ * (MAX_HZ / MIN_HZ).powf(fraction)
    }

    pub fn y_of(&self, db: f32) -> f32 {
        (0.5 - db / (2.0 * RANGE_DB)) * self.height
    }

    /// The gain at a pixel row, limited to the plot.
    pub fn db_at(&self, y: f32) -> f32 {
        let fraction = (y / self.height).clamp(0.0, 1.0);
        (0.5 - fraction) * 2.0 * RANGE_DB
    }

    /// `count` frequencies, evenly spread over the pixel columns (so evenly on the log axis).
    pub fn curve_freqs(&self, count: usize) -> Vec<f32> {
        let last = count.saturating_sub(1).max(1) as f32;
        (0..count)
            .map(|i| self.hz_at(i as f32 / last * self.width))
            .collect()
    }

    /// The points of a curve, in pixels. Gains beyond the plot are limited to its edge.
    pub fn curve_points(&self, freqs: &[f32], db: &[f32]) -> Vec<(f32, f32)> {
        freqs
            .iter()
            .zip(db)
            .map(|(&hz, &db)| (self.x_of(hz), self.y_of(db.clamp(-RANGE_DB, RANGE_DB))))
            .collect()
    }

    /// Where the handle of a band sits. A band with no gain (a low or high pass) sits on the
    /// 0 dB line.
    pub fn handle_of(&self, band: &Band) -> Option<(f32, f32)> {
        let hz = get(band, Field::Freq)?;
        let db = get(band, Field::Gain).unwrap_or(0.0);
        Some((self.x_of(hz), self.y_of(db.clamp(-RANGE_DB, RANGE_DB))))
    }

    /// The band whose handle is nearest to a point and within `radius` pixels of it.
    pub fn nearest_band(&self, node: &Node, x: f32, y: f32, radius: f32) -> Option<usize> {
        let Node::Eq { bands, .. } = node else {
            return None;
        };
        bands
            .iter()
            .enumerate()
            .filter_map(|(i, band)| {
                let (hx, hy) = self.handle_of(band)?;
                Some((i, (hx - x).hypot(hy - y)))
            })
            .filter(|(_, distance)| *distance <= radius)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AXES: Axes = Axes {
        width: 800.0,
        height: 300.0,
    };

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3 * b.abs().max(1.0)
    }

    #[test]
    fn the_axes_run_from_the_corners_and_round_trip() {
        assert!(close(AXES.x_of(MIN_HZ), 0.0));
        assert!(close(AXES.x_of(MAX_HZ), 800.0));
        assert!(close(AXES.y_of(0.0), 150.0));
        assert!(close(AXES.y_of(RANGE_DB), 0.0));
        assert!(close(AXES.y_of(-RANGE_DB), 300.0));
        for hz in [20.0, 100.0, 1_000.0, 20_000.0] {
            assert!(close(AXES.hz_at(AXES.x_of(hz)), hz), "{hz}");
        }
        for db in [-18.0, -3.5, 0.0, 12.0] {
            assert!(close(AXES.db_at(AXES.y_of(db)), db), "{db}");
        }
    }

    #[test]
    fn a_point_outside_the_plot_is_limited_to_its_edge() {
        assert!(close(AXES.hz_at(-50.0), MIN_HZ));
        assert!(close(AXES.hz_at(5_000.0), MAX_HZ));
        assert!(close(AXES.db_at(-10.0), RANGE_DB));
        assert!(close(AXES.db_at(900.0), -RANGE_DB));
    }

    #[test]
    fn the_curve_samples_cover_the_whole_axis_in_order() {
        let freqs = AXES.curve_freqs(200);
        assert_eq!(freqs.len(), 200);
        assert!(close(freqs[0], MIN_HZ) && close(freqs[199], MAX_HZ));
        assert!(freqs.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(AXES.curve_freqs(0).is_empty());
        assert_eq!(AXES.curve_freqs(1).len(), 1);
    }

    #[test]
    fn curve_points_stay_inside_the_plot() {
        let points = AXES.curve_points(&[100.0, 1_000.0], &[40.0, -40.0]);
        assert!(close(points[0].1, 0.0) && close(points[1].1, 300.0));
    }

    fn eq(text: &str) -> Node {
        let config =
            sfx_engine::Config::parse(&format!(r#"{{ "version": 1, "chain": [ {text} ] }}"#))
                .unwrap();
        config.chain.into_iter().next().unwrap()
    }

    #[test]
    fn the_handle_of_a_band_sits_at_its_frequency_and_gain() {
        let node = eq(r#"{ "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 1 },
                { "type": "high_pass", "freq": 40 } ] }"#);
        let Node::Eq { bands, .. } = &node else {
            panic!()
        };
        let (x, y) = AXES.handle_of(&bands[0]).unwrap();
        assert!(close(x, AXES.x_of(1_000.0)) && close(y, AXES.y_of(6.0)));
        let (_, y) = AXES.handle_of(&bands[1]).unwrap();
        assert!(close(y, 150.0), "a high-pass sits on the 0 dB line");
    }

    #[test]
    fn the_nearest_handle_within_reach_is_picked() {
        let node = eq(r#"{ "type": "eq", "bands": [
                { "type": "peaking", "freq": 1000, "gain_db": 6, "q": 1 },
                { "type": "peaking", "freq": 1100, "gain_db": 6, "q": 1 } ] }"#);
        let (x, y) = (AXES.x_of(1_000.0), AXES.y_of(6.0));
        assert_eq!(AXES.nearest_band(&node, x, y, 16.0), Some(0));
        let (x1, _) = (AXES.x_of(1_100.0), 0.0);
        assert_eq!(
            AXES.nearest_band(&node, x1, y, 16.0),
            Some(1),
            "closer to the second"
        );
        assert_eq!(AXES.nearest_band(&node, x, y + 200.0, 16.0), None);
        let preamp = eq(r#"{ "type": "preamp", "gain_db": 0 }"#);
        assert_eq!(AXES.nearest_band(&preamp, x, y, 16.0), None);
    }
}
