//! Flush-to-zero for the audio thread (D-39).
//!
//! A filter whose sound has died away ends up with numbers so small that the processor handles
//! them in a slow special mode (denormals), many times slower than normal ones. The two
//! control bits below make the processor treat such numbers as zero. The thread belongs to
//! `audiodg.exe`, so the old setting is put back when the guard goes out of scope.

/// Flush-to-zero (bit 15): a denormal result becomes zero.
const FLUSH_TO_ZERO: u32 = 1 << 15;
/// Denormals-are-zero (bit 6): a denormal input counts as zero.
const DENORMALS_ARE_ZERO: u32 = 1 << 6;

/// While it lives, denormal numbers are treated as zero on this thread.
#[derive(Debug)]
pub struct DenormalGuard {
    saved: u32,
}

impl DenormalGuard {
    pub fn new() -> Self {
        let saved = read_mxcsr();
        write_mxcsr(saved | FLUSH_TO_ZERO | DENORMALS_ARE_ZERO);
        Self { saved }
    }
}

impl Default for DenormalGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for DenormalGuard {
    fn drop(&mut self) {
        write_mxcsr(self.saved);
    }
}

/// The SSE control and status register of this thread (x64 only; elsewhere there is nothing
/// to set and 0 is returned).
#[cfg(target_arch = "x86_64")]
fn read_mxcsr() -> u32 {
    let mut value: u32 = 0;
    // SAFETY: `stmxcsr` stores the 32-bit register at the given address, which is valid.
    unsafe {
        std::arch::asm!(
            "stmxcsr [{ptr}]",
            ptr = in(reg) &raw mut value,
            options(nostack, preserves_flags)
        );
    }
    value
}

#[cfg(target_arch = "x86_64")]
fn write_mxcsr(value: u32) {
    // SAFETY: `ldmxcsr` loads the register from a valid address. Only values that were read
    // from it, with two control bits set, are ever written back, so no reserved bit is set.
    unsafe {
        std::arch::asm!(
            "ldmxcsr [{ptr}]",
            ptr = in(reg) &raw const value,
            options(nostack, readonly, preserves_flags)
        );
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn read_mxcsr() -> u32 {
    0
}

#[cfg(not(target_arch = "x86_64"))]
fn write_mxcsr(_value: u32) {}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use std::hint::black_box;

    #[test]
    fn the_guard_sets_the_two_bits_and_puts_the_old_value_back() {
        let before = read_mxcsr();
        {
            let _guard = DenormalGuard::new();
            let inside = read_mxcsr();
            assert_eq!(inside & FLUSH_TO_ZERO, FLUSH_TO_ZERO);
            assert_eq!(inside & DENORMALS_ARE_ZERO, DENORMALS_ARE_ZERO);
        }
        assert_eq!(read_mxcsr(), before);
    }

    #[test]
    fn a_denormal_result_becomes_zero_only_inside_the_guard() {
        let tiny = black_box(1.0e-30_f32);
        let smaller = black_box(1.0e-10_f32);
        assert!(
            (tiny * smaller).abs() > 0.0,
            "1e-40 is a denormal, not zero"
        );
        {
            let _guard = DenormalGuard::new();
            assert_eq!(black_box(tiny) * black_box(smaller), 0.0);
        }
        assert!((black_box(tiny) * black_box(smaller)).abs() > 0.0);
    }
}
