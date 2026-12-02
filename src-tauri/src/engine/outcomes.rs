//! Master outcomes in the order the master's contracts were sold.
//!
//! Some outcomes need a lookup first (a sell whose buy was never seen, or the contracts sold during a
//! disconnect). Later outcomes wait behind them, so the log never reads `01` when the master did `10`.

use std::collections::VecDeque;

#[derive(Debug, PartialEq)]
enum Slot {
    Ready(bool),
    Contract(String),
    Backfill,
}

#[derive(Debug, Default)]
pub struct OutcomeQueue {
    slots: VecDeque<Slot>,
}

impl OutcomeQueue {
    pub fn push(&mut self, win: bool) {
        self.slots.push_back(Slot::Ready(win));
    }

    /// Hold a place for a contract whose result is being looked up.
    pub fn hold_contract(&mut self, contract_id: String) {
        self.slots.push_back(Slot::Contract(contract_id));
    }

    /// Hold a place for the contracts sold while disconnected.
    pub fn hold_backfill(&mut self) {
        self.slots.push_back(Slot::Backfill);
    }

    /// The looked-up result, or `None` when the lookup failed and the place is given up.
    pub fn resolve_contract(&mut self, contract_id: &str, win: Option<bool>) {
        if let Some(i) = self
            .slots
            .iter()
            .position(|s| *s == Slot::Contract(contract_id.into()))
        {
            match win {
                Some(win) => self.slots[i] = Slot::Ready(win),
                None => {
                    self.slots.remove(i);
                }
            }
        }
    }

    /// Fill the oldest backfill place with what was sold during the gap, oldest first.
    pub fn resolve_backfill(&mut self, wins: Vec<bool>) {
        if let Some(i) = self.slots.iter().position(|s| *s == Slot::Backfill) {
            self.slots.remove(i);
            for (offset, win) in wins.into_iter().enumerate() {
                self.slots.insert(i + offset, Slot::Ready(win));
            }
        }
    }

    /// Outcomes ready to append to the log, oldest first, up to the first one still waiting.
    pub fn drain_ready(&mut self) -> Vec<bool> {
        let mut ready = Vec::new();
        while let Some(Slot::Ready(win)) = self.slots.front() {
            ready.push(*win);
            self.slots.pop_front();
        }
        ready
    }

    /// Some outcome is still being looked up: the log may be missing results.
    pub fn has_pending(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| !matches!(slot, Slot::Ready(_)))
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passes_outcomes_straight_through() {
        let mut queue = OutcomeQueue::default();
        queue.push(true);
        queue.push(false);
        assert_eq!(queue.drain_ready(), [true, false]);
        assert_eq!(queue.drain_ready(), Vec::<bool>::new());
    }

    #[test]
    fn later_outcomes_wait_for_a_lookup() {
        let mut queue = OutcomeQueue::default();
        queue.hold_contract("7".into());
        queue.push(false);
        assert_eq!(queue.drain_ready(), Vec::<bool>::new());
        assert!(queue.has_pending());

        queue.resolve_contract("7", Some(true));
        assert!(!queue.has_pending());
        assert_eq!(queue.drain_ready(), [true, false]);
    }

    #[test]
    fn a_failed_lookup_gives_up_its_place() {
        let mut queue = OutcomeQueue::default();
        queue.push(true);
        queue.hold_contract("7".into());
        queue.push(false);

        queue.resolve_contract("7", None);
        assert_eq!(queue.drain_ready(), [true, false]);
    }

    #[test]
    fn a_backfill_slots_in_before_newer_outcomes() {
        let mut queue = OutcomeQueue::default();
        queue.push(true);
        queue.hold_backfill();
        queue.push(true);
        assert_eq!(queue.drain_ready(), [true]);

        queue.resolve_backfill(vec![false, false]);
        assert_eq!(queue.drain_ready(), [false, false, true]);
    }
}
