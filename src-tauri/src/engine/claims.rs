//! Follower contracts tied to a match by this process. The engine and the recovery of earlier
//! sessions share one set, so two searches running at once can never tie the same contract.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default)]
pub struct Claims(Arc<Mutex<HashSet<String>>>);

impl Claims {
    /// Tie this contract to a match. False when something else already has it.
    pub fn claim(&self, contract_id: &str) -> bool {
        self.set().insert(contract_id.to_string())
    }

    pub fn contains(&self, contract_id: &str) -> bool {
        self.set().contains(contract_id)
    }

    pub fn all(&self) -> HashSet<String> {
        self.set().clone()
    }

    fn set(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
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
}
