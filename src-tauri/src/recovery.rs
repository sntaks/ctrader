//! Trades a past session left unfinished (the app closed, or the session stopped mid-trade) are
//! looked up again once the same follower account connects. Recovery only reads from Deriv: it
//! never buys or sells.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::deriv::limiter::RateLimiter;
use crate::deriv::messages::number;
use crate::deriv::{ClientHandle, DerivError};
use crate::engine::claims::{Claims, RecoveryClaim};
use crate::engine::master::contract_profit;
use crate::engine::runner::{
    BoughtContract, MatchRecord, MatchStatus, find_bought_contract, numeric,
};
use crate::store::db::History;

/// How far before a match to look for the contract its buy may have opened.
const SLACK_SECS: u64 = 10;

pub const NOT_FOUND: &str =
    "The app closed before Deriv confirmed this buy, and Deriv shows no matching contract.";

#[derive(Clone)]
pub struct Recovery {
    history: History,
    limiter: Arc<RateLimiter>,
    /// Follower contracts tied to a match, shared with the engine.
    claims: Claims,
    notify: Arc<dyn Fn(&MatchRecord) + Send + Sync>,
    busy: Arc<AtomicBool>,
    /// Longest wait between checks of a contract that is still open.
    max_wait: Duration,
}

impl Recovery {
    pub fn new(
        history: History,
        limiter: Arc<RateLimiter>,
        claims: Claims,
        notify: Arc<dyn Fn(&MatchRecord) + Send + Sync>,
        max_wait: Duration,
    ) -> Self {
        Self {
            history,
            limiter,
            claims,
            notify,
            busy: Arc::new(AtomicBool::new(false)),
            max_wait,
        }
    }

    /// Start a check in the background unless one is already running.
    pub fn on_follower_connected(&self, follower: ClientHandle) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(error) = this.run(&follower).await {
                tracing::warn!(%error, "could not finish checking unfinished trades; will retry on reconnect");
            }
            this.busy.store(false, Ordering::SeqCst);
        });
    }

    /// Resolve every unfinished match of this follower account. Returns when all are settled or
    /// marked failed, or with an error (they are then retried on the next connect).
    pub async fn run(&self, follower: &ClientHandle) -> Result<(), String> {
        let pending = self
            .history
            .unsettled_matches(follower.account_id())
            .map_err(|e| e.to_string())?;
        if pending.is_empty() {
            return Ok(());
        }
        tracing::info!(count = pending.len(), "checking trades left unfinished");

        let mut taken = self
            .history
            .known_follower_contracts()
            .map_err(|e| e.to_string())?;
        let mut open = Vec::new();

        for mut record in pending {
            if record.follower_contract_id.is_none() {
                let since = ((record.matched_at / 1000.0) as u64).saturating_sub(SLACK_SECS);
                let wanted = BoughtContract::of_record(&record);
                let found = loop {
                    taken.extend(self.claims.all());
                    let found =
                        find_bought_contract(follower, &self.limiter, &wanted, since, &taken)
                            .await
                            .map_err(|e| e.to_string())?;
                    let Some(contract_id) = found else {
                        break None;
                    };
                    match self.claims.claim_for_recovery(&contract_id, &wanted, since) {
                        RecoveryClaim::Claimed => break Some(Some(contract_id)),
                        // The engine tied it while this search ran: look again without it.
                        RecoveryClaim::Taken => {
                            taken.insert(contract_id);
                        }
                        // It may be a live buy's own contract: never tie it now. The next
                        // follower connect checks this match again.
                        RecoveryClaim::Deferred => break Some(None),
                    }
                };

                match found {
                    Some(None) => {
                        tracing::info!(match_id = %record.match_id, "a live buy like this one is unresolved; checking again later");
                        continue;
                    }
                    Some(Some(contract_id)) => {
                        tracing::info!(match_id = %record.match_id, %contract_id, "found the contract of an unconfirmed buy");
                        taken.insert(contract_id.clone());
                        record.follower_contract_id = Some(contract_id.clone());
                        record.status = MatchStatus::Open;
                        record.message = None;
                        if let Err(error) = self.save(&record) {
                            self.claims.release(&contract_id);
                            return Err(error);
                        }
                    }
                    None => {
                        tracing::info!(match_id = %record.match_id, "unconfirmed buy has no contract; marked failed");
                        record.status = MatchStatus::BuyFailed;
                        record.message = Some(NOT_FOUND.into());
                        self.save(&record)?;
                        continue;
                    }
                }
            }
            open.push(record);
        }

        while !open.is_empty() {
            let mut next_expiry: Option<u64> = None;
            let mut still_open = Vec::new();

            for mut record in open {
                let contract_id = record.follower_contract_id.clone().unwrap_or_default();
                self.limiter.acquire().await;
                let response = match follower
                    .request(
                        json!({"proposal_open_contract": 1, "contract_id": numeric(&contract_id)}),
                    )
                    .await
                {
                    Ok(response) => response,
                    Err(error @ (DerivError::Disconnected | DerivError::Timeout)) => {
                        return Err(error.to_string());
                    }
                    // This contract cannot be read; the others still can.
                    Err(error) => {
                        tracing::warn!(match_id = %record.match_id, %contract_id, %error, "could not look up an unfinished trade");
                        let message = format!(
                            "Deriv could not show contract {contract_id}: {error} Check the follower account."
                        );
                        if record.message.as_deref() != Some(message.as_str()) {
                            record.message = Some(message);
                            self.save(&record)?;
                        }
                        continue;
                    }
                };
                let contract = &response["proposal_open_contract"];

                match contract_profit(contract) {
                    Some(profit) => {
                        tracing::info!(match_id = %record.match_id, %contract_id, profit, "unfinished trade settled");
                        record.status = if profit > 0.0 {
                            MatchStatus::Won
                        } else {
                            MatchStatus::Lost
                        };
                        record.profit = Some(profit);
                        record.message = None;
                        self.save(&record)?;
                    }
                    None => {
                        if let Some(expiry) = number(&contract["date_expiry"]) {
                            let expiry = expiry as u64;
                            next_expiry = Some(next_expiry.map_or(expiry, |e| e.min(expiry)));
                        }
                        still_open.push(record);
                    }
                }
            }

            open = still_open;
            if !open.is_empty() {
                let until_expiry = next_expiry
                    .map(|e| Duration::from_secs(e.saturating_sub(now_secs()) + 2))
                    .unwrap_or(self.max_wait);
                tokio::time::sleep(until_expiry.clamp(Duration::from_millis(50), self.max_wait))
                    .await;
            }
        }
        Ok(())
    }

    fn save(&self, record: &MatchRecord) -> Result<(), String> {
        self.history
            .update_match(record, now_millis())
            .map_err(|e| e.to_string())?;
        (self.notify)(record);
        Ok(())
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
