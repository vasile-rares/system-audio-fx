//! Undo and redo of the chain (D-86). A step holds a whole copy of the chain as it was before
//! one gesture, plus what was selected then; going back swaps it with the chain being edited.
//! It lives only in the window.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sfx_engine::Config;

/// How many steps are kept; the oldest is dropped past it.
pub const MAX_STEPS: usize = 100;

/// Steps of the same kind closer than this are one (the wheel on a Q turns many times).
pub const MERGE_WITHIN: Duration = Duration::from_millis(500);

/// The chain and what was selected in it at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub config: Config,
    pub selected: usize,
    pub band: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// What to put back.
    pub mark: Mark,
    /// What the gesture did, in a few words ("moved a band").
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    undo: VecDeque<Step>,
    redo: VecDeque<Step>,
    /// The kind and time of the last step recorded, for merging.
    last: Option<(String, Instant)>,
}

impl History {
    /// A gesture ended: `before` is how things were when it began, `now_config` how the chain is
    /// now. Nothing is recorded when it changed nothing. A new step empties redo.
    pub fn record(
        &mut self,
        before: Mark,
        label: impl Into<String>,
        now_config: &Config,
        at: Instant,
        merge: bool,
    ) {
        if &before.config == now_config {
            return;
        }
        let label = label.into();
        self.redo.clear();
        if merge
            && self.last.as_ref().is_some_and(|(last, when)| {
                *last == label && at.saturating_duration_since(*when) < MERGE_WITHIN
            })
        {
            self.last = Some((label, at));
            return;
        }
        self.push_undo(Step {
            mark: before,
            label: label.clone(),
        });
        self.last = Some((label, at));
    }

    /// Goes one step back. `current` is how things are now; redo will bring them back.
    pub fn undo(&mut self, current: Mark) -> Option<Step> {
        let step = self.undo.pop_back()?;
        self.last = None;
        self.redo.push_back(Step {
            mark: current,
            label: step.label.clone(),
        });
        Some(step)
    }

    pub fn redo(&mut self, current: Mark) -> Option<Step> {
        let step = self.redo.pop_back()?;
        self.last = None;
        self.push_undo(Step {
            mark: current,
            label: step.label.clone(),
        });
        Some(step)
    }

    /// What undo would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.undo.back().map(|step| step.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.back().map(|step| step.label.as_str())
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn push_undo(&mut self, step: Step) {
        if self.undo.len() >= MAX_STEPS {
            self.undo.pop_front();
        }
        self.undo.push_back(step);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sfx_engine::{Headroom, Node};

    fn config(gain_db: f32) -> Config {
        Config {
            version: sfx_engine::CONFIG_VERSION,
            headroom: Headroom::Auto,
            chain: vec![Node::Preamp {
                id: Some("pre".into()),
                gain_db,
                bypass: false,
            }],
        }
    }

    fn mark(gain_db: f32) -> Mark {
        Mark {
            config: config(gain_db),
            selected: 0,
            band: 0,
        }
    }

    fn gain(config: &Config) -> f32 {
        match &config.chain[0] {
            Node::Preamp { gain_db, .. } => *gain_db,
            _ => unreachable!(),
        }
    }

    #[test]
    fn undo_gives_back_what_was_before_and_redo_what_was_undone() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "changed a value", &config(3.0), t, false);

        let back = history.undo(mark(3.0)).unwrap();
        assert!((gain(&back.mark.config) - 0.0).abs() < 1e-6);
        assert_eq!(back.label, "changed a value");

        let forward = history.redo(mark(0.0)).unwrap();
        assert!((gain(&forward.mark.config) - 3.0).abs() < 1e-6);
        assert!(history.redo(mark(3.0)).is_none());
    }

    #[test]
    fn a_gesture_that_changed_nothing_is_not_a_step() {
        let mut history = History::default();
        history.record(
            mark(1.0),
            "changed a value",
            &config(1.0),
            Instant::now(),
            false,
        );
        assert!(history.undo_label().is_none());
    }

    #[test]
    fn a_new_step_empties_redo() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "a", &config(1.0), t, false);
        history.undo(mark(1.0)).unwrap();
        assert_eq!(history.redo_label(), Some("a"));
        history.record(mark(0.0), "b", &config(2.0), t, false);
        assert!(history.redo_label().is_none());
        assert_eq!(history.undo_label(), Some("b"));
    }

    #[test]
    fn steps_come_back_in_the_reverse_order() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "first", &config(1.0), t, false);
        history.record(mark(1.0), "second", &config(2.0), t, false);
        assert_eq!(history.undo(mark(2.0)).unwrap().label, "second");
        assert_eq!(history.undo(mark(1.0)).unwrap().label, "first");
        assert!(history.undo(mark(0.0)).is_none());
    }

    #[test]
    fn quick_steps_of_one_kind_merge_when_asked_to() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "changed a Q", &config(1.0), t, true);
        let soon = t + Duration::from_millis(200);
        history.record(mark(1.0), "changed a Q", &config(2.0), soon, true);
        let later = soon + Duration::from_millis(200);
        history.record(mark(2.0), "changed a Q", &config(3.0), later, true);

        let back = history.undo(mark(3.0)).unwrap();
        assert!((gain(&back.mark.config) - 0.0).abs() < 1e-6, "one step");
        assert!(history.undo(mark(0.0)).is_none());
    }

    #[test]
    fn a_pause_or_another_kind_starts_a_new_step() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "changed a Q", &config(1.0), t, true);
        history.record(
            mark(1.0),
            "changed a Q",
            &config(2.0),
            t + MERGE_WITHIN + Duration::from_millis(1),
            true,
        );
        history.record(
            mark(2.0),
            "moved a band",
            &config(3.0),
            t + MERGE_WITHIN + Duration::from_millis(2),
            true,
        );
        let mut steps = 0;
        while history.undo(mark(0.0)).is_some() {
            steps += 1;
        }
        assert_eq!(steps, 3);
    }

    #[test]
    fn steps_that_are_not_asked_to_merge_do_not() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "changed a value", &config(1.0), t, false);
        history.record(mark(1.0), "changed a value", &config(2.0), t, false);
        assert!(history.undo(mark(2.0)).is_some());
        assert!(history.undo(mark(1.0)).is_some());
    }

    #[test]
    fn only_the_last_hundred_steps_are_kept() {
        let mut history = History::default();
        let t = Instant::now();
        for i in 0..(MAX_STEPS + 20) {
            history.record(
                mark(i as f32),
                "changed a value",
                &config(i as f32 + 1.0),
                t,
                false,
            );
        }
        let mut steps = 0;
        let mut oldest = f32::MAX;
        while let Some(step) = history.undo(mark(0.0)) {
            oldest = gain(&step.mark.config);
            steps += 1;
        }
        assert_eq!(steps, MAX_STEPS);
        assert!((oldest - 20.0).abs() < 1e-6);
    }

    #[test]
    fn clearing_forgets_everything() {
        let mut history = History::default();
        let t = Instant::now();
        history.record(mark(0.0), "a", &config(1.0), t, false);
        history.undo(mark(1.0)).unwrap();
        history.clear();
        assert!(history.undo_label().is_none());
        assert!(history.redo_label().is_none());
    }
}
