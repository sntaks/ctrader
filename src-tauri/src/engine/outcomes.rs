//! Master outcomes in the order the master's contracts were sold.
//!
//! Some outcomes need a lookup first (a sell whose buy was never seen, or the contracts sold during a
//! disconnect). Later outcomes wait behind them, so the log never reads `01` when the master did `10`.

use std::collections::VecDeque;

/// A settled master contract.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub contract_id: String,
    pub win: bool,
}

#[derive(Debug, PartialEq)]
enum Slot {
    Ready(Outcome),
    Contract(String),
    Backfill,
}

#[derive(Debug)]
struct Entry {
    slot: Slot,
    /// Queued before the log was last reset: recorded, but kept out of the log.
    muted: bool,
}

#[derive(Debug, Default)]
pub struct OutcomeQueue {
    slots: VecDeque<Entry>,
}

impl OutcomeQueue {
    pub fn push(&mut self, outcome: Outcome) {
        self.queue(Slot::Ready(outcome));
    }

    /// Hold a place for a contract whose result is being looked up.
    pub fn hold_contract(&mut self, contract_id: String) {
        self.queue(Slot::Contract(contract_id));
    }

    /// Hold a place for the contracts sold while disconnected.
    pub fn hold_backfill(&mut self) {
        self.queue(Slot::Backfill);
    }

    /// Everything queued so far belongs before a log reset (Resume): keep it out of the new log.
    pub fn mute_queued(&mut self) {
        for entry in &mut self.slots {
            entry.muted = true;
        }
    }

    fn queue(&mut self, slot: Slot) {
        self.slots.push_back(Entry { slot, muted: false });
    }

    /// The looked-up result, or `None` when the lookup failed and the place is given up.
    pub fn resolve_contract(&mut self, contract_id: &str, win: Option<bool>) {
        if let Some(i) = self
            .slots
            .iter()
            .position(|e| e.slot == Slot::Contract(contract_id.into()))
        {
            match win {
                Some(win) => {
                    self.slots[i].slot = Slot::Ready(Outcome {
                        contract_id: contract_id.into(),
                        win,
                    })
                }
                None => {
                    self.slots.remove(i);
                }
            }
        }
    }

    /// Fill the oldest backfill place with what was sold during the gap, oldest first.
    pub fn resolve_backfill(&mut self, outcomes: Vec<Outcome>) {
        if let Some(i) = self.slots.iter().position(|e| e.slot == Slot::Backfill) {
            let muted = self.slots.remove(i).is_some_and(|e| e.muted);
            for (offset, outcome) in outcomes.into_iter().enumerate() {
                let slot = Slot::Ready(outcome);
                self.slots.insert(i + offset, Entry { slot, muted });
            }
        }
    }

    /// Outcomes ready to append to the log, oldest first, up to the first one still waiting.
    pub fn drain_ready(&mut self) -> Vec<Outcome> {
        self.drain_ready_marked()
            .into_iter()
            .map(|(outcome, _)| outcome)
            .collect()
    }

    /// Like [`Self::drain_ready`], with whether each outcome is muted (kept out of the log).
    pub fn drain_ready_marked(&mut self) -> Vec<(Outcome, bool)> {
        let mut ready = Vec::new();
        while let Some(Entry {
            slot: Slot::Ready(_),
            ..
        }) = self.slots.front()
        {
            if let Some(Entry {
                slot: Slot::Ready(outcome),
                muted,
            }) = self.slots.pop_front()
            {
                ready.push((outcome, muted));
            }
        }
        ready
    }

    /// Some outcome is still being looked up: the log may be missing results.
    pub fn has_pending(&self) -> bool {
        self.slots
            .iter()
            .any(|entry| !matches!(entry.slot, Slot::Ready(_)))
    }

    pub fn clear(&mut self) {
        self.slots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn o(contract_id: &str, win: bool) -> Outcome {
        Outcome {
            contract_id: contract_id.into(),
            win,
        }
    }

    fn wins(outcomes: Vec<Outcome>) -> Vec<bool> {
        outcomes.into_iter().map(|o| o.win).collect()
    }

    #[test]
    fn passes_outcomes_straight_through() {
        let mut queue = OutcomeQueue::default();
        queue.push(o("p", true));
        queue.push(o("p", false));
        assert_eq!(wins(queue.drain_ready()), [true, false]);
        assert_eq!(wins(queue.drain_ready()), Vec::<bool>::new());
    }

    #[test]
    fn later_outcomes_wait_for_a_lookup() {
        let mut queue = OutcomeQueue::default();
        queue.hold_contract("7".into());
        queue.push(o("p", false));
        assert_eq!(wins(queue.drain_ready()), Vec::<bool>::new());
        assert!(queue.has_pending());

        queue.resolve_contract("7", Some(true));
        assert!(!queue.has_pending());
        assert_eq!(wins(queue.drain_ready()), [true, false]);
    }

    #[test]
    fn a_failed_lookup_gives_up_its_place() {
        let mut queue = OutcomeQueue::default();
        queue.push(o("p", true));
        queue.hold_contract("7".into());
        queue.push(o("p", false));

        queue.resolve_contract("7", None);
        assert_eq!(wins(queue.drain_ready()), [true, false]);
    }

    #[test]
    fn a_backfill_slots_in_before_newer_outcomes() {
        let mut queue = OutcomeQueue::default();
        queue.push(o("p", true));
        queue.hold_backfill();
        queue.push(o("p", true));
        assert_eq!(wins(queue.drain_ready()), [true]);

        queue.resolve_backfill(vec![o("b1", false), o("b2", false)]);
        assert_eq!(wins(queue.drain_ready()), [false, false, true]);
    }

    #[test]
    fn outcomes_queued_before_a_mute_stay_out_of_the_log() {
        let mut queue = OutcomeQueue::default();
        queue.hold_contract("paused".into());
        queue.hold_backfill();
        queue.mute_queued();
        queue.push(o("after", true));

        queue.resolve_contract("paused", Some(true));
        queue.resolve_backfill(vec![o("gap", false)]);
        let drained: Vec<(String, bool)> = queue
            .drain_ready_marked()
            .into_iter()
            .map(|(outcome, muted)| (outcome.contract_id, muted))
            .collect();
        assert_eq!(
            drained,
            [
                ("paused".to_string(), true),
                ("gap".to_string(), true),
                ("after".to_string(), false)
            ]
        );
    }
}
