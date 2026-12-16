//! What the spectrum panel shows: the engine's bands (dBFS), tilted so that music looks flat,
//! smoothed so that a band rises at once and falls slowly, and mapped onto the panel's fixed
//! scale (D-83). The time is passed in, so the fall is tested without waiting.

use std::time::{Duration, Instant};

use sfx_ipc::protocol::SpectrumResult;

/// The bottom and the top of the panel, in dBFS.
pub const FLOOR_DB: f32 = -90.0;
pub const CEIL_DB: f32 = -6.0;
/// The grid lines of the panel.
pub const GRID_DB: [f32; 2] = [-60.0, -30.0];
/// Music loses about this much per octave towards the treble; adding it back makes an average
/// song look level instead of sloping away (pink noise is flat with 3 dB, 4.5 is the usual taste).
pub const TILT_DB_PER_OCTAVE: f32 = 4.5;
const TILT_CENTRE_HZ: f32 = 1000.0;
/// How fast a band falls, in dB per second.
const FALL_DB_PER_SECOND: f32 = 24.0;
/// No new picture for this long: the engine is not computing (no audio, or stopped).
const STALE_AFTER: Duration = Duration::from_millis(1000);
/// Below this the input is taken for silence (the engine writes -120 for nothing at all).
const SILENCE_DB: f32 = -100.0;

/// Where a level sits on the panel, 0 (bottom) to 1 (top).
pub fn fraction(db: f32) -> f32 {
    if !db.is_finite() {
        return 0.0;
    }
    ((db - FLOOR_DB) / (CEIL_DB - FLOOR_DB)).clamp(0.0, 1.0)
}

/// The tilt added at a frequency, in dB.
pub fn tilt_db(hz: f32) -> f32 {
    TILT_DB_PER_OCTAVE * (hz / TILT_CENTRE_HZ).log2()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Band {
    db: f32,
    at: Instant,
}

fn fall(db: f32, at: Instant, now: Instant) -> f32 {
    db - FALL_DB_PER_SECOND * now.saturating_duration_since(at).as_secs_f32()
}

/// The bands of one signal.
#[derive(Debug, Clone, Default)]
struct Trace {
    bands: Vec<Band>,
}

impl Trace {
    fn update(&mut self, db: &[f32], tilt: &[f32], now: Instant) {
        self.bands.truncate(db.len());
        for (i, (raw, tilt)) in db.iter().zip(tilt).enumerate() {
            let new = if raw.is_finite() {
                raw + tilt
            } else {
                f32::NEG_INFINITY
            };
            match self.bands.get_mut(i) {
                Some(band) => {
                    if new >= fall(band.db, band.at, now) {
                        *band = Band { db: new, at: now };
                    }
                }
                None => self.bands.push(Band { db: new, at: now }),
            }
        }
    }

    fn fractions(&self, now: Instant) -> Vec<f32> {
        self.bands
            .iter()
            .map(|band| fraction(fall(band.db, band.at, now)))
            .collect()
    }
}

/// Before and after, with what the panel needs to place them on the frequency axis.
#[derive(Debug, Clone)]
pub struct Spectrum {
    version: u32,
    sequence: Option<u32>,
    fresh_at: Option<Instant>,
    silent: bool,
    low_hz: f32,
    per_octave: u32,
    tilt: Vec<f32>,
    input: Trace,
    output: Trace,
}

impl Default for Spectrum {
    fn default() -> Self {
        Self {
            version: 0,
            sequence: None,
            fresh_at: None,
            silent: true,
            low_hz: 20.0,
            per_octave: 12,
            tilt: Vec::new(),
            input: Trace::default(),
            output: Trace::default(),
        }
    }
}

impl Spectrum {
    /// An answer of the tray, taken at `now`. The same sequence as the last one changes nothing.
    pub fn update(&mut self, result: &SpectrumResult, now: Instant) {
        self.version = result.version;
        if result.version == 0 {
            self.clear();
            self.version = 0;
            return;
        }
        if self.sequence == Some(result.sequence) {
            return;
        }
        self.sequence = Some(result.sequence);
        self.fresh_at = Some(now);
        if result.low_hz != self.low_hz
            || result.bands_per_octave != self.per_octave
            || self.tilt.len() != result.input_db.len()
        {
            self.low_hz = result.low_hz;
            self.per_octave = result.bands_per_octave.max(1);
            self.tilt = (0..result.input_db.len())
                .map(|band| tilt_db(self.band_hz(band)))
                .collect();
        }
        self.silent = result.input_db.iter().all(|db| *db < SILENCE_DB);
        self.input.update(&result.input_db, &self.tilt, now);
        self.output.update(&result.output_db, &self.tilt, now);
    }

    /// Forgets everything shown (the panel was switched off, or the connection was lost).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The engine has a spectrum to give; false for an older audio engine.
    pub fn available(&self) -> bool {
        self.version != 0
    }

    /// Nothing to draw yet: no picture of this engine arrived lately, or it is silent.
    pub fn waiting(&self, now: Instant) -> bool {
        self.silent
            || self
                .fresh_at
                .is_none_or(|at| now.saturating_duration_since(at) > STALE_AFTER)
    }

    pub fn band_hz(&self, band: usize) -> f32 {
        self.low_hz * 2.0_f32.powf(band as f32 / self.per_octave as f32)
    }

    /// Each band of the signal before the chain, 0..=1 on the panel, at `now`.
    pub fn input(&self, now: Instant) -> Vec<f32> {
        self.input.fractions(now)
    }

    /// The same after the chain.
    pub fn output(&self, now: Instant) -> Vec<f32> {
        self.output.fractions(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(sequence: u32, input: f32, output: f32) -> SpectrumResult {
        SpectrumResult {
            version: 1,
            sequence,
            low_hz: 20.0,
            bands_per_octave: 12,
            input_db: vec![input; 121],
            output_db: vec![output; 121],
        }
    }

    #[test]
    fn the_scale_maps_the_floor_to_zero_and_the_ceiling_to_one() {
        assert_eq!(fraction(FLOOR_DB), 0.0);
        assert_eq!(fraction(CEIL_DB), 1.0);
        assert_eq!(fraction(-200.0), 0.0);
        assert_eq!(fraction(0.0), 1.0);
        assert_eq!(fraction(f32::NAN), 0.0);
        assert!((fraction(-48.0) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn the_tilt_is_zero_at_one_khz_and_rises_by_the_set_amount_per_octave() {
        assert!(tilt_db(1000.0).abs() < 1e-6);
        assert!((tilt_db(2000.0) - TILT_DB_PER_OCTAVE).abs() < 1e-4);
        assert!((tilt_db(500.0) + TILT_DB_PER_OCTAVE).abs() < 1e-4);
    }

    #[test]
    fn band_frequencies_start_at_the_low_one_and_double_every_octave() {
        let mut spectrum = Spectrum::default();
        spectrum.update(&result(1, -40.0, -40.0), Instant::now());
        assert!((spectrum.band_hz(0) - 20.0).abs() < 1e-4);
        assert!((spectrum.band_hz(12) - 40.0).abs() < 1e-3);
        assert!((spectrum.band_hz(120) - 20.0 * 1024.0).abs() < 1.0);
    }

    #[test]
    fn a_level_rises_at_once_and_falls_slowly() {
        let start = Instant::now();
        let mut spectrum = Spectrum::default();
        spectrum.update(&result(1, -30.0, -30.0), start);
        // Band 36 is centred on 20 * 2^3 = 160 Hz; the tilt there is negative.
        let tilt = tilt_db(spectrum.band_hz(36));
        let high = spectrum.input(start)[36];
        assert!((high - fraction(-30.0 + tilt)).abs() < 1e-5);

        spectrum.update(&result(2, -90.0, -90.0), start + Duration::from_millis(50));
        let later = start + Duration::from_millis(1050);
        let fallen = spectrum.input(later)[36];
        assert!((fallen - fraction(-30.0 + tilt - 24.0 * 1.05)).abs() < 0.02);
        assert!(fallen < high);

        spectrum.update(&result(3, -20.0, -20.0), later);
        assert!(spectrum.input(later)[36] > high);
    }

    #[test]
    fn the_same_sequence_changes_nothing() {
        let start = Instant::now();
        let mut spectrum = Spectrum::default();
        spectrum.update(&result(5, -30.0, -30.0), start);
        let before = spectrum.input(start);
        spectrum.update(&result(5, -10.0, -10.0), start);
        assert_eq!(spectrum.input(start), before);
    }

    #[test]
    fn version_zero_means_not_available_and_empties_the_traces() {
        let start = Instant::now();
        let mut spectrum = Spectrum::default();
        spectrum.update(&result(1, -30.0, -30.0), start);
        assert!(spectrum.available());
        let old = SpectrumResult {
            version: 0,
            sequence: 0,
            low_hz: 20.0,
            bands_per_octave: 12,
            input_db: Vec::new(),
            output_db: Vec::new(),
        };
        spectrum.update(&old, start);
        assert!(!spectrum.available());
        assert!(spectrum.input(start).is_empty());
    }

    #[test]
    fn it_waits_for_audio_while_silent_or_when_no_new_picture_comes() {
        let start = Instant::now();
        let mut spectrum = Spectrum::default();
        assert!(spectrum.waiting(start));
        spectrum.update(&result(1, -120.0, -120.0), start);
        assert!(spectrum.waiting(start));
        spectrum.update(&result(2, -40.0, -40.0), start);
        assert!(!spectrum.waiting(start));
        assert!(spectrum.waiting(start + Duration::from_millis(1500)));
    }

    #[test]
    fn a_non_finite_band_is_the_floor() {
        let start = Instant::now();
        let mut spectrum = Spectrum::default();
        let mut bad = result(1, -40.0, -40.0);
        bad.input_db[3] = f32::NAN;
        spectrum.update(&bad, start);
        assert_eq!(spectrum.input(start)[3], 0.0);
    }
}
