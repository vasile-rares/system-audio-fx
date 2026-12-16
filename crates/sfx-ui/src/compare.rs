//! A/B: two variants of the chain, one of them heard (D-84). The chain being edited is always
//! the heard one, so everything else in the window keeps working on it; this holds the other
//! variant and swaps it in. It lives only in the window.

use sfx_engine::Config;

use crate::chain::Chain;
use crate::history::History;

/// Two variants differing by less than this sound equally loud (the usual limit for a fair
/// comparison is about half a dB).
pub const EQUAL_LOUDNESS_DB: f32 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    A,
    B,
}

impl Slot {
    pub fn letter(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
        }
    }

    fn other(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Compare {
    active: Slot,
    /// The variant that is not heard.
    other: Config,
    /// The undo history of the variant that is not heard (D-86); the window swaps it with its
    /// own when it swaps the variants.
    pub history: History,
}

impl Compare {
    /// Starts at A, with B a copy of the chain as it is now (and a history of its own: none).
    pub fn start(chain: &Chain) -> Self {
        Self {
            active: Slot::A,
            other: chain.config().clone(),
            history: History::default(),
        }
    }

    pub fn active(&self) -> Slot {
        self.active
    }

    /// Makes `slot` the heard variant. `true` when that changed the chain, so it must be sent.
    pub fn select(&mut self, slot: Slot, chain: &mut Chain) -> bool {
        if slot == self.active {
            return false;
        }
        chain.swap_config(&mut self.other);
        self.active = slot;
        true
    }

    pub fn toggle(&mut self, chain: &mut Chain) {
        self.select(self.active.other(), chain);
    }

    /// How much louder B is than A, in dB (negative: quieter), as the engine would estimate
    /// it for a stream at `sample_rate`.
    pub fn b_minus_a_db(&self, chain: &Chain, sample_rate: u32) -> f32 {
        let heard = chain.config().estimated_gain_db(sample_rate);
        let silent = self.other.estimated_gain_db(sample_rate);
        match self.active {
            Slot::A => silent - heard,
            Slot::B => heard - silent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Catalog;
    use sfx_ipc::protocol::ConfigGetResult;

    fn chain_with_gain(gain_db: f32) -> Chain {
        let got = ConfigGetResult {
            revision: "r1".into(),
            own_config: true,
            config: serde_json::json!({ "version": 1, "chain": [
                { "type": "preamp", "id": "pre", "gain_db": gain_db } ] }),
            live_values: 0,
        };
        Chain::from_result(&got).unwrap()
    }

    fn gain(chain: &Chain) -> f32 {
        chain.config().estimated_gain_db(48_000)
    }

    #[test]
    fn b_starts_as_a_copy_of_the_chain_and_a_is_heard() {
        let chain = chain_with_gain(-3.0);
        let compare = Compare::start(&chain);
        assert_eq!(compare.active(), Slot::A);
        assert!(compare.b_minus_a_db(&chain, 48_000).abs() < 1e-4);
        assert!((gain(&chain) + 3.0).abs() < 1e-3);
    }

    #[test]
    fn each_variant_keeps_its_own_edits_across_switches() {
        let catalog = Catalog::builtin();
        let mut chain = chain_with_gain(-3.0);
        let mut compare = Compare::start(&chain);

        assert!(compare.select(Slot::B, &mut chain));
        chain.set_node_value(0, 4.0, &catalog).unwrap();
        assert!((gain(&chain) - 4.0).abs() < 1e-3);

        compare.toggle(&mut chain);
        assert_eq!(compare.active(), Slot::A);
        assert!((gain(&chain) + 3.0).abs() < 1e-3, "A is as it was");

        compare.toggle(&mut chain);
        assert!((gain(&chain) - 4.0).abs() < 1e-3, "B kept its edit");
    }

    #[test]
    fn selecting_the_slot_that_is_heard_changes_nothing() {
        let mut chain = chain_with_gain(0.0);
        let mut compare = Compare::start(&chain);
        assert!(!compare.select(Slot::A, &mut chain));
        assert!(compare.select(Slot::B, &mut chain));
        assert!(!compare.select(Slot::B, &mut chain));
    }

    #[test]
    fn the_loudness_difference_is_b_minus_a_whichever_is_heard() {
        let catalog = Catalog::builtin();
        let mut chain = chain_with_gain(0.0);
        let mut compare = Compare::start(&chain);
        compare.select(Slot::B, &mut chain);
        chain.set_node_value(0, 2.5, &catalog).unwrap();
        assert!((compare.b_minus_a_db(&chain, 48_000) - 2.5).abs() < 1e-3);
        compare.select(Slot::A, &mut chain);
        assert!((compare.b_minus_a_db(&chain, 48_000) - 2.5).abs() < 1e-3);
    }

    #[test]
    fn swapping_does_not_touch_the_revision() {
        let mut chain = chain_with_gain(0.0);
        let mut compare = Compare::start(&chain);
        compare.toggle(&mut chain);
        assert_eq!(chain.revision(), "r1");
    }
}
