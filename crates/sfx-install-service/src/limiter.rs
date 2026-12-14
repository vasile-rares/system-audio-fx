//! A brake for repairs: if something keeps undoing them, stop and say so (D-64).
//!
//! At most `MAX_REPAIRS` repairs of one thing in `WINDOW_SECS`; the next one is refused and the
//! thing is in conflict for `RETRY_SECS`, after which exactly one attempt is allowed again. The
//! clock is passed in (seconds, any origin), as in the tray's `apprules`, so tests need no sleeps.

use std::collections::HashMap;

pub const MAX_REPAIRS: usize = 3;
pub const WINDOW_SECS: u64 = 10 * 60;
pub const RETRY_SECS: u64 = 60 * 60;

#[derive(Debug, Default)]
struct Entry {
    repairs: Vec<u64>,
    conflict_until: Option<u64>,
}

/// One entry per key: a device ID, or `"files"` for the DLL and the class registrations.
#[derive(Debug, Default)]
pub struct RepairLimiter {
    entries: HashMap<String, Entry>,
}

impl RepairLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks to repair `key` at time `now`; `true` also counts the repair.
    pub fn allow(&mut self, key: &str, now: u64) -> bool {
        let entry = self.entries.entry(key.to_string()).or_default();
        if let Some(until) = entry.conflict_until {
            if now < until {
                return false;
            }
            // One retry: the history is full again after it, so a second failure within the
            // window is a conflict at once.
            entry.conflict_until = None;
            entry.repairs = vec![now; MAX_REPAIRS - 1];
        }
        entry
            .repairs
            .retain(|&t| now.saturating_sub(t) < WINDOW_SECS);
        if entry.repairs.len() >= MAX_REPAIRS {
            entry.conflict_until = Some(now + RETRY_SECS);
            return false;
        }
        entry.repairs.push(now);
        true
    }

    /// `key` was refused and is waiting for its retry.
    pub fn in_conflict(&self, key: &str, now: u64) -> bool {
        self.entries
            .get(key)
            .and_then(|e| e.conflict_until)
            .is_some_and(|until| now < until)
    }

    /// `device repair` by hand: forget the history of `key`.
    pub fn reset(&mut self, key: &str) {
        self.entries.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_repairs_pass_and_the_fourth_is_a_conflict() {
        let mut limiter = RepairLimiter::new();
        assert!(limiter.allow("a", 0));
        assert!(limiter.allow("a", 60));
        assert!(limiter.allow("a", 120));
        assert!(!limiter.in_conflict("a", 130));
        assert!(!limiter.allow("a", 180));
        assert!(limiter.in_conflict("a", 180));
    }

    #[test]
    fn repairs_spread_over_more_than_the_window_never_conflict() {
        let mut limiter = RepairLimiter::new();
        for i in 0..20 {
            assert!(limiter.allow("a", i * (WINDOW_SECS / 2 + 1)), "repair {i}");
        }
    }

    #[test]
    fn a_conflict_holds_for_an_hour_then_allows_one_attempt() {
        let mut limiter = RepairLimiter::new();
        for t in [0, 1, 2] {
            assert!(limiter.allow("a", t));
        }
        assert!(!limiter.allow("a", 3));
        assert!(!limiter.allow("a", 3 + RETRY_SECS - 1));
        assert!(limiter.in_conflict("a", 3 + RETRY_SECS - 1));

        let retry = 3 + RETRY_SECS;
        assert!(limiter.allow("a", retry));
        assert!(!limiter.in_conflict("a", retry));
        // It failed again: the next attempt is a conflict at once, not three more tries.
        assert!(!limiter.allow("a", retry + 5));
        assert!(limiter.in_conflict("a", retry + 5));
    }

    #[test]
    fn a_retry_that_holds_goes_back_to_normal() {
        let mut limiter = RepairLimiter::new();
        for t in [0, 1, 2] {
            assert!(limiter.allow("a", t));
        }
        assert!(!limiter.allow("a", 3));
        let retry = 3 + RETRY_SECS;
        assert!(limiter.allow("a", retry));
        // Nothing for longer than the window, then a new problem: three repairs again.
        let later = retry + WINDOW_SECS + 1;
        assert!(limiter.allow("a", later));
        assert!(limiter.allow("a", later + 1));
        assert!(limiter.allow("a", later + 2));
        assert!(!limiter.allow("a", later + 3));
    }

    #[test]
    fn keys_do_not_share_a_history() {
        let mut limiter = RepairLimiter::new();
        for t in [0, 1, 2] {
            assert!(limiter.allow("a", t));
        }
        assert!(!limiter.allow("a", 3));
        assert!(limiter.allow("b", 3));
    }

    #[test]
    fn reset_forgets_a_conflict() {
        let mut limiter = RepairLimiter::new();
        for t in [0, 1, 2] {
            assert!(limiter.allow("a", t));
        }
        assert!(!limiter.allow("a", 3));
        limiter.reset("a");
        assert!(!limiter.in_conflict("a", 4));
        assert!(limiter.allow("a", 4));
    }
}
