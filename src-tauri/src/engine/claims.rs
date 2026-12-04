//! Follower contracts tied to a match by this process, and the live buys still waiting to learn
//! theirs. The engine and the recovery of earlier sessions share one lock, so two searches running
//! at once can never tie the same contract, and recovery never takes a contract a live buy may own.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::runner::{BUY_WINDOW_SECS, BoughtContract};

#[derive(Debug, Clone, Default)]
pub struct Claims(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    claimed: HashSet<String>,
    /// match_id → what its unresolved live buy would open, and when it was sent at the earliest.
    pending: HashMap<String, (BoughtContract, u64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RecoveryClaim {
    Claimed,
    /// Something else already has it.
    Taken,
    /// A live buy just like this one is still unresolved: the contract may be its own.
    Deferred,
}

impl Claims {
    /// Tie this contract to a match. False when something else already has it.
    pub fn claim(&self, contract_id: &str) -> bool {
        self.state().claimed.insert(contract_id.to_string())
    }

    /// Recovery's claim for a match bought like `wanted`, searched from `since` (Unix seconds).
    /// Never claims while a live buy that could have opened this contract is unresolved.
    pub fn claim_for_recovery(
        &self,
        contract_id: &str,
        wanted: &BoughtContract,
        since: u64,
    ) -> RecoveryClaim {
        let mut state = self.state();
        let live_twin = state.pending.values().any(|(live, sent_at)| {
            live.same_as(wanted) && *sent_at <= since + BUY_WINDOW_SECS
        });
        if live_twin {
            RecoveryClaim::Deferred
        } else if state.claimed.insert(contract_id.to_string()) {
            RecoveryClaim::Claimed
        } else {
            RecoveryClaim::Taken
        }
    }

    pub fn release(&self, contract_id: &str) {
        self.state().claimed.remove(contract_id);
    }

    /// A live buy is about to be sent. Register it before sending, so its contract never exists
    /// on Deriv unannounced.
    pub fn buy_pending(&self, match_id: &str, wanted: BoughtContract, sent_at: u64) {
        self.state()
            .pending
            .insert(match_id.to_string(), (wanted, sent_at));
    }

    /// The live buy resolved (or is no longer tracked here).
    pub fn buy_resolved(&self, match_id: &str) {
        self.state().pending.remove(match_id);
    }

    pub fn contains(&self, contract_id: &str) -> bool {
        self.state().claimed.contains(contract_id)
    }

    pub fn all(&self) -> HashSet<String> {
        self.state().claimed.clone()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contract_is_claimed_once_across_clones() {
        let engine = Claims::default();
        let recovery = engine.clone();
        assert!(engine.claim("7"));
        assert!(!recovery.claim("7"));
        assert!(recovery.contains("7"));
    }

    fn wanted() -> BoughtContract {
        BoughtContract {
            symbol: "R_50".into(),
            contract_type: "DIGITEVEN".into(),
            stake: 1.0,
        }
    }

    const SINCE: u64 = 1_000;

    #[test]
    fn a_matching_pending_live_buy_defers_recovery() {
        let claims = Claims::default();
        claims.buy_pending("live", wanted(), SINCE + 5);
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Deferred
        );
        assert!(!claims.contains("7"), "a deferred contract is not claimed");
    }

    #[test]
    fn a_live_buy_sent_exactly_at_the_window_edge_still_defers() {
        let claims = Claims::default();
        claims.buy_pending("live", wanted(), SINCE + BUY_WINDOW_SECS);
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Deferred
        );
    }

    #[test]
    fn a_different_buy_or_one_sent_after_the_window_does_not_defer() {
        let claims = Claims::default();
        claims.buy_pending(
            "other",
            BoughtContract {
                stake: 2.0,
                ..wanted()
            },
            SINCE,
        );
        claims.buy_pending("late", wanted(), SINCE + BUY_WINDOW_SECS + 1);
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Claimed
        );
    }

    #[test]
    fn a_contract_already_claimed_is_taken() {
        let claims = Claims::default();
        assert!(claims.claim("7"));
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Taken
        );
    }

    #[test]
    fn recovery_claims_once_the_live_buy_resolves() {
        let claims = Claims::default();
        claims.buy_pending("live", wanted(), SINCE);
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Deferred
        );
        claims.buy_resolved("live");
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Claimed
        );
        assert!(claims.contains("7"));
    }

    #[test]
    fn release_frees_a_claim() {
        let claims = Claims::default();
        assert_eq!(
            claims.claim_for_recovery("7", &wanted(), SINCE),
            RecoveryClaim::Claimed
        );
        claims.release("7");
        assert!(!claims.contains("7"));
        assert!(claims.claim("7"));
    }
}
