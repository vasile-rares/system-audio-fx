//! The memory block shared by the engine and the tray (D-46, D-47).
//!
//! Every field is an atomic, so the whole block is safe to use through `&` from two processes
//! at once. All-zero bytes are a valid, empty block: a freshly sized file needs no setup except
//! the magic and version in the header.

use std::sync::atomic::Ordering::{Acquire, Release};
use std::sync::atomic::{AtomicU32, AtomicU64};

/// "SFXI", written last when a block is first prepared.
pub const MAGIC: u32 = 0x5346_5849;
/// Bumped when the layout changes; a file of another version is not used.
pub const LAYOUT_VERSION: u32 = 1;
/// How many live parameters the table holds.
pub const LIVE_ENTRIES: usize = 64;
/// Channels with a meter; more channels are not metered.
pub const METER_CHANNELS: usize = 8;
/// Words reserved for the spectrum samples of M6.
pub const SPECTRUM_WORDS: usize = 1024;

/// What the engine writes in `SPECTRUM_VERSION_WORD`; 0 (never written) means an engine without a
/// spectrum (D-83).
pub const SPECTRUM_VERSION: u32 = 1;
/// The spectrum's bands: 1/12 octave, the first one centred on `SPECTRUM_LOW_HZ`, up to 20.5 kHz.
pub const SPECTRUM_BANDS: usize = 121;
pub const SPECTRUM_LOW_HZ: f32 = 20.0;
pub const SPECTRUM_PER_OCTAVE: usize = 12;
/// A counter the tray raises each time a window asks; the engine computes while it moves.
pub const SPECTRUM_REQUEST_WORD: usize = 0;
pub const SPECTRUM_VERSION_WORD: usize = 1;
/// Raised by the engine after each new set of bands.
pub const SPECTRUM_SEQUENCE_WORD: usize = 2;
/// The bands as `f32` bits in dB below full scale, then those of the output.
pub const SPECTRUM_INPUT_WORD: usize = 8;
pub const SPECTRUM_OUTPUT_WORD: usize = SPECTRUM_INPUT_WORD + SPECTRUM_BANDS;
const _: () = assert!(SPECTRUM_OUTPUT_WORD + SPECTRUM_BANDS <= SPECTRUM_WORDS);

/// What the engine writes in `COST_VERSION_WORD`; 0 means an engine that cannot say what the chain
/// costs (D-85). The cost words live in the same reserved area, after the spectrum's.
pub const COST_VERSION: u32 = 1;
/// Effects with a figure of their own; the engine times no more than this.
pub const COST_MAX_STAGES: usize = 16;
pub const COST_BASE: usize = 512;
/// Raised by the tray each time a window asks; the engine times the chain while it moves.
pub const COST_REQUEST_WORD: usize = COST_BASE;
pub const COST_VERSION_WORD: usize = COST_BASE + 1;
/// Raised by the engine after each new set of figures.
pub const COST_SEQUENCE_WORD: usize = COST_BASE + 2;
pub const COST_STAGE_COUNT_WORD: usize = COST_BASE + 3;
/// The whole chain's share of one core, in parts per million (1_000_000 is a full core).
pub const COST_TOTAL_PPM_WORD: usize = COST_BASE + 4;
/// The longest block, in microseconds.
pub const COST_WORST_US_WORD: usize = COST_BASE + 5;
/// How long a block of audio lasts, in microseconds: the time one block may take.
pub const COST_BLOCK_US_WORD: usize = COST_BASE + 6;
/// The latency of the whole chain, in frames.
pub const COST_LATENCY_WORD: usize = COST_BASE + 7;
/// Then, for each stage: the config node it comes from plus one (0: none), its share in parts
/// per million, its latency in frames.
pub const COST_STAGES_WORD: usize = COST_BASE + 16;
pub const COST_WORDS_PER_STAGE: usize = 3;
const _: () = assert!(COST_BASE >= SPECTRUM_OUTPUT_WORD + SPECTRUM_BANDS);
const _: () = assert!(COST_STAGES_WORD + COST_MAX_STAGES * COST_WORDS_PER_STAGE <= SPECTRUM_WORDS);

/// The table is full and the key is not in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableFull;

/// A 32-bit key for a parameter path such as `eq-main.band3.gain_db` (FNV-1a). Never 0, which
/// marks an empty entry. The writer checks that two names it uses do not collide.
pub fn key_hash(name: &str) -> u32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    hash.max(1)
}

fn pack(key: u32, value: f32) -> u64 {
    (u64::from(key) << 32) | u64::from(value.to_bits())
}

fn key_of(entry: u64) -> u32 {
    (entry >> 32) as u32
}

fn value_of(entry: u64) -> f32 {
    f32::from_bits(entry as u32)
}

#[repr(C)]
#[derive(Debug)]
pub struct Header {
    pub magic: AtomicU32,
    pub layout_version: AtomicU32,
    /// Raised by the tray after it saved the config: the engine then drops the live overlay.
    pub generation: AtomicU32,
    reserved: AtomicU32,
}

/// Live parameter values, tray to engine. Each entry packs a key and an `f32` value into one
/// `u64`, so a reader never sees a key of one write with the value of another.
#[repr(C)]
#[derive(Debug)]
pub struct LiveTable {
    entries: [AtomicU64; LIVE_ENTRIES],
}

/// What the engine side has already seen of a `LiveTable`.
#[derive(Debug)]
pub struct LiveCursor {
    seen: [u64; LIVE_ENTRIES],
}

impl LiveCursor {
    pub fn new() -> Self {
        Self {
            seen: [0; LIVE_ENTRIES],
        }
    }

    /// Forgets everything seen, so the next `changes` reports every entry again.
    pub fn reset(&mut self) {
        self.seen = [0; LIVE_ENTRIES];
    }
}

impl Default for LiveCursor {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTable {
    /// Sets the value of `key`, taking a free entry when it is new. Only one writer is expected.
    /// Key 0 is reserved for "empty" and is refused like a full table.
    pub fn set(&self, key: u32, value: f32) -> Result<(), TableFull> {
        if key == 0 {
            return Err(TableFull);
        }
        let mut free = None;
        for (index, entry) in self.entries.iter().enumerate() {
            match key_of(entry.load(Acquire)) {
                found if found == key => {
                    entry.store(pack(key, value), Release);
                    return Ok(());
                }
                0 => {
                    free.get_or_insert(index);
                }
                _ => {}
            }
        }
        let index = free.ok_or(TableFull)?;
        self.entries[index].store(pack(key, value), Release);
        Ok(())
    }

    pub fn get(&self, key: u32) -> Option<f32> {
        if key == 0 {
            return None;
        }
        self.entries
            .iter()
            .map(|entry| entry.load(Acquire))
            .find(|&entry| key_of(entry) == key)
            .map(value_of)
    }

    /// Empties the table.
    pub fn clear(&self) {
        for entry in &self.entries {
            entry.store(0, Release);
        }
    }

    /// Calls `f(key, value)` for every entry that is new or different since the last call with
    /// this cursor. Does not allocate.
    pub fn changes(&self, cursor: &mut LiveCursor, mut f: impl FnMut(u32, f32)) {
        for (entry, seen) in self.entries.iter().zip(&mut cursor.seen) {
            let now = entry.load(Acquire);
            if now != *seen {
                *seen = now;
                if key_of(now) != 0 {
                    f(key_of(now), value_of(now));
                }
            }
        }
    }
}

/// Levels of the last block, engine to tray: `f32` bits, per channel.
#[repr(C)]
#[derive(Debug)]
pub struct Meters {
    pub in_peak: [AtomicU32; METER_CHANNELS],
    pub in_rms: [AtomicU32; METER_CHANNELS],
    pub out_peak: [AtomicU32; METER_CHANNELS],
    pub out_rms: [AtomicU32; METER_CHANNELS],
}

/// How the engine is doing, engine to tray.
#[repr(C)]
#[derive(Debug)]
pub struct Status {
    /// One of the `MODE_*` values.
    pub mode: AtomicU32,
    pub sample_rate: AtomicU32,
    pub channels: AtomicU32,
    /// Graph swaps done so far.
    pub swaps: AtomicU32,
    /// Raised about every 10 ms by the engine's control thread while the stream is locked.
    pub heartbeat: AtomicU32,
    /// Busy time as thousandths of one core.
    pub cpu_permille: AtomicU32,
    /// Live values the engine has noticed so far (a diagnostic for the tray and the tests).
    pub live_seen: AtomicU32,
    /// `sfx_engine::CONFIG_FORMAT` of the engine that wrote this file; 0 when the engine is older
    /// than the field. It sits in what was padding, so the layout did not change.
    pub config_format: AtomicU32,
    pub blocks: AtomicU64,
}

pub const MODE_STOPPED: u32 = 0;
pub const MODE_ACTIVE: u32 = 1;
pub const MODE_BYPASS: u32 = 2;
pub const MODE_FAULTED: u32 = 3;

#[repr(C)]
#[derive(Debug)]
pub struct SharedBlock {
    pub header: Header,
    pub live: LiveTable,
    pub meters: Meters,
    pub status: Status,
    /// Space for the spectrum samples (M6), so that adding them does not move anything.
    pub spectrum: [AtomicU32; SPECTRUM_WORDS],
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, size_of};

    fn table() -> LiveTable {
        // All-zero is a valid empty table, exactly as in a new file.
        LiveTable {
            entries: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    fn changes_of(table: &LiveTable, cursor: &mut LiveCursor) -> Vec<(u32, f32)> {
        let mut seen = Vec::new();
        table.changes(cursor, |key, value| seen.push((key, value)));
        seen.sort_by_key(|&(key, _)| key);
        seen
    }

    #[test]
    fn the_key_of_a_name_is_stable_and_never_zero() {
        // FNV-1a 32-bit of "a" is a published test vector.
        assert_eq!(key_hash("a"), 0xe40c_292c);
        assert_ne!(key_hash(""), 0);
        assert_ne!(
            key_hash("eq-main.band3.gain_db"),
            key_hash("eq-main.band3.freq")
        );
    }

    #[test]
    fn a_value_written_can_be_read_back() {
        let table = table();
        let key = key_hash("pre.gain_db");
        assert_eq!(table.get(key), None);
        table.set(key, -3.5).unwrap();
        assert_eq!(table.get(key), Some(-3.5));
    }

    #[test]
    fn setting_a_key_again_replaces_its_value_without_using_another_entry() {
        let table = table();
        let key = key_hash("pre.gain_db");
        for value in [1.0, 2.0, 3.0] {
            table.set(key, value).unwrap();
        }
        assert_eq!(table.get(key), Some(3.0));
        let mut cursor = LiveCursor::new();
        assert_eq!(changes_of(&table, &mut cursor), [(key, 3.0)]);
    }

    #[test]
    fn a_full_table_refuses_a_new_key_but_still_updates_old_ones() {
        let table = table();
        for key in 1..=LIVE_ENTRIES as u32 {
            table.set(key, key as f32).unwrap();
        }
        assert_eq!(table.set(1000, 0.0), Err(TableFull));
        table.set(7, -1.0).unwrap();
        assert_eq!(table.get(7), Some(-1.0));
    }

    #[test]
    fn key_zero_is_refused_because_it_marks_an_empty_entry() {
        assert_eq!(table().set(0, 1.0), Err(TableFull));
    }

    #[test]
    fn changes_reports_each_change_once() {
        let table = table();
        let (a, b) = (key_hash("a.x"), key_hash("b.y"));
        let mut cursor = LiveCursor::new();
        assert!(changes_of(&table, &mut cursor).is_empty());

        table.set(a, 1.0).unwrap();
        table.set(b, 2.0).unwrap();
        let mut expected = vec![(a, 1.0), (b, 2.0)];
        expected.sort_by_key(|&(key, _)| key);
        assert_eq!(changes_of(&table, &mut cursor), expected);
        assert!(
            changes_of(&table, &mut cursor).is_empty(),
            "nothing new the second time"
        );

        table.set(a, 1.5).unwrap();
        assert_eq!(changes_of(&table, &mut cursor), [(a, 1.5)]);
        table.set(a, 1.5).unwrap();
        assert!(changes_of(&table, &mut cursor).is_empty(), "same value");
    }

    #[test]
    fn a_reset_cursor_reports_everything_again() {
        let table = table();
        let key = key_hash("a.x");
        table.set(key, 1.0).unwrap();
        let mut cursor = LiveCursor::new();
        assert_eq!(changes_of(&table, &mut cursor).len(), 1);
        cursor.reset();
        assert_eq!(changes_of(&table, &mut cursor), [(key, 1.0)]);
    }

    #[test]
    fn clearing_empties_the_table_and_a_cursor_sees_nothing_to_report() {
        let table = table();
        let key = key_hash("a.x");
        table.set(key, 1.0).unwrap();
        let mut cursor = LiveCursor::new();
        changes_of(&table, &mut cursor);

        table.clear();
        assert_eq!(table.get(key), None);
        assert!(changes_of(&table, &mut cursor).is_empty());
        // The same value written after a clear is news again.
        table.set(key, 1.0).unwrap();
        assert_eq!(changes_of(&table, &mut cursor), [(key, 1.0)]);
    }

    #[test]
    fn the_block_has_the_layout_both_sides_compile_against() {
        // A change here is a change of `LAYOUT_VERSION`: update both.
        assert_eq!(align_of::<SharedBlock>(), 8);
        assert_eq!(size_of::<Header>(), 16);
        assert_eq!(size_of::<LiveTable>(), 512);
        assert_eq!(size_of::<Meters>(), 128);
        assert_eq!(size_of::<Status>(), 40);
        assert_eq!(size_of::<SharedBlock>(), 16 + 512 + 128 + 40 + 4096);
    }
}
