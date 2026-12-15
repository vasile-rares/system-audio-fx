//! When the service restarts the Windows Audio service after a repair (D-72).
//!
//! A repaired slot is only taken by `audiodg` after a restart of the audio service (D-66, and
//! seen again after a real driver update), and the restart cuts the sound for a few seconds. The
//! owner chose to restart at once, without waiting for silence; what stays is a limit, so that a
//! driver that keeps undoing the repair cannot cut the sound again and again. Pure: the clock is
//! passed in and nothing here touches Windows.

/// At least this long between two restarts, so one update that changes the endpoint twice in half
/// a minute is followed by two restarts but nothing faster than that.
pub const COOLDOWN_SECS: u64 = 20;
/// At most [`MAX_IN_WINDOW`] restarts in this many seconds.
pub const WINDOW_SECS: u64 = 10 * 60;
pub const MAX_IN_WINDOW: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing was repaired since the last restart.
    Nothing,
    Restart,
    /// A restart is wanted but the last one was too recent; ask again in a few seconds.
    Wait,
    /// A restart is wanted but there were already [`MAX_IN_WINDOW`] lately.
    Limited,
}

#[derive(Debug, Default)]
pub struct AudioRestart {
    pending: bool,
    /// When the restarts were tried (also the ones that failed), oldest first.
    tried: Vec<u64>,
}

impl AudioRestart {
    pub fn new() -> Self {
        Self::default()
    }

    /// Something was repaired or followed: the sound will not have it before a restart.
    pub fn want(&mut self) {
        self.pending = true;
    }

    /// A restart is still owed, so the service should look again soon instead of in 5 minutes.
    pub fn pending(&self) -> bool {
        self.pending
    }

    pub fn poll(&mut self, now: u64) -> Decision {
        self.tried
            .retain(|&at| now.saturating_sub(at) < WINDOW_SECS);
        if !self.pending {
            return Decision::Nothing;
        }
        if self.tried.len() >= MAX_IN_WINDOW {
            return Decision::Limited;
        }
        match self.tried.last() {
            Some(&last) if now.saturating_sub(last) < COOLDOWN_SECS => Decision::Wait,
            _ => Decision::Restart,
        }
    }

    /// A restart was tried, whether it worked or not: a failing one must not be retried in a loop.
    pub fn tried(&mut self, now: u64) {
        self.tried.push(now);
        self.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_restarted_unless_something_was_repaired() {
        let mut r = AudioRestart::new();
        assert_eq!(r.poll(1000), Decision::Nothing);
        assert!(!r.pending());
    }

    #[test]
    fn a_repair_is_followed_by_one_restart_and_then_quiet() {
        let mut r = AudioRestart::new();
        r.want();
        assert!(r.pending());
        assert_eq!(r.poll(1000), Decision::Restart);
        r.tried(1000);
        assert!(!r.pending());
        assert_eq!(r.poll(1001), Decision::Nothing);
    }

    #[test]
    fn a_second_repair_right_after_waits_for_the_cooldown() {
        let mut r = AudioRestart::new();
        r.want();
        r.tried(1000);
        r.want();
        assert_eq!(r.poll(1000 + COOLDOWN_SECS - 1), Decision::Wait);
        assert!(r.pending());
        assert_eq!(r.poll(1000 + COOLDOWN_SECS), Decision::Restart);
    }

    #[test]
    fn a_driver_that_undoes_the_repair_over_and_over_is_limited_until_the_window_passes() {
        let mut r = AudioRestart::new();
        for i in 0..MAX_IN_WINDOW as u64 {
            r.want();
            let at = 1000 + i * COOLDOWN_SECS;
            assert_eq!(r.poll(at), Decision::Restart);
            r.tried(at);
        }
        r.want();
        let last = 1000 + (MAX_IN_WINDOW as u64 - 1) * COOLDOWN_SECS;
        assert_eq!(r.poll(last + COOLDOWN_SECS), Decision::Limited);
        assert!(r.pending(), "still owed, it is only held back");
        assert_eq!(r.poll(1000 + WINDOW_SECS), Decision::Restart);
    }

    #[test]
    fn a_restart_that_failed_counts_and_is_not_retried_by_itself() {
        let mut r = AudioRestart::new();
        r.want();
        r.tried(1000);
        assert_eq!(r.poll(1030), Decision::Nothing);
    }
}
