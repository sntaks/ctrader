//! Port of Laravel's `MasterStreamProcessor` outcome rule, without the I/O.
//!
//! A buy is remembered with its price; the matching sell scores it: win when the sale amount beats
//! the buy price (profit ≤ 0, ties and refunds included, is a loss). A sell whose buy was never
//! seen (placed before Start or during a gap) asks for the contract instead of being dropped.

use std::collections::{HashMap, HashSet, VecDeque};

use serde_json::Value;

use crate::deriv::messages::{id, number};

/// How many scored contract IDs are remembered to ignore repeats (e.g. a backfill overlapping the stream).
const RECORDED_MEMORY: usize = 500;

#[derive(Debug, Clone, PartialEq)]
pub enum MasterEvent {
    /// The master bought: fetch the contract details to decide on a copy.
    Bought { contract_id: String },
    /// A master contract settled.
    Outcome { contract_id: String, win: bool },
    /// A sell whose buy price is unknown: fetch the contract and call [`MasterTracker::outcome_from_contract`].
    NeedsContract { contract_id: String },
}

#[derive(Debug, Default)]
pub struct MasterTracker {
    buy_prices: HashMap<String, f64>,
    recorded: HashSet<String>,
    recorded_order: VecDeque<String>,
}

impl MasterTracker {
    /// Read one `transaction` stream payload (the inner `transaction` object).
    pub fn on_transaction(&mut self, transaction: &Value) -> Option<MasterEvent> {
        let contract_id = id(&transaction["contract_id"])?;
        let amount = number(&transaction["amount"]);

        match transaction["action"].as_str()? {
            "buy" => {
                if let Some(amount) = amount {
                    self.buy_prices.insert(contract_id.clone(), amount.abs());
                }
                Some(MasterEvent::Bought { contract_id })
            }
            "sell" => match (self.buy_prices.remove(&contract_id), amount) {
                (Some(buy_price), Some(sold_for)) => {
                    self.record(contract_id, sold_for - buy_price > 0.0)
                }
                _ if self.recorded.contains(&contract_id) => None,
                _ => Some(MasterEvent::NeedsContract { contract_id }),
            },
            _ => None,
        }
    }

    /// Score a contract from its `proposal_open_contract` payload, once Deriv reports it sold.
    pub fn outcome_from_contract(&mut self, contract: &Value) -> Option<MasterEvent> {
        let contract_id = id(&contract["contract_id"])?;
        let win = contract_profit(contract)? > 0.0;
        self.buy_prices.remove(&contract_id);
        self.record(contract_id, win)
    }

    /// Score a closed contract from a `profit_table` row (gap backfill).
    pub fn outcome_from_row(&mut self, row: &Value) -> Option<MasterEvent> {
        let contract_id = id(&row["contract_id"])?;
        let win = number(&row["sell_price"])? - number(&row["buy_price"])? > 0.0;
        self.buy_prices.remove(&contract_id);
        self.record(contract_id, win)
    }

    fn record(&mut self, contract_id: String, win: bool) -> Option<MasterEvent> {
        if !self.recorded.insert(contract_id.clone()) {
            return None;
        }

        self.recorded_order.push_back(contract_id.clone());
        if self.recorded_order.len() > RECORDED_MEMORY
            && let Some(oldest) = self.recorded_order.pop_front()
        {
            self.recorded.remove(&oldest);
        }

        Some(MasterEvent::Outcome { contract_id, win })
    }
}

/// Profit of a sold contract (`is_sold` = 1): `profit`, or else `sell_price − buy_price`. `None` while open.
pub fn contract_profit(contract: &Value) -> Option<f64> {
    if number(&contract["is_sold"]) != Some(1.0) {
        return None;
    }

    number(&contract["profit"])
        .or_else(|| Some(number(&contract["sell_price"])? - number(&contract["buy_price"])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tx(action: &str, contract_id: u64, amount: f64) -> Value {
        json!({"action": action, "contract_id": contract_id, "amount": amount})
    }

    fn outcome(contract_id: &str, win: bool) -> Option<MasterEvent> {
        Some(MasterEvent::Outcome {
            contract_id: contract_id.into(),
            win,
        })
    }

    #[test]
    fn a_buy_asks_for_the_contract() {
        let mut tracker = MasterTracker::default();
        assert_eq!(
            tracker.on_transaction(&tx("buy", 777, -2.0)),
            Some(MasterEvent::Bought {
                contract_id: "777".into()
            })
        );
    }

    #[test]
    fn scores_sells_against_the_buy_price() {
        let mut tracker = MasterTracker::default();
        tracker.on_transaction(&tx("buy", 1, -2.0));
        tracker.on_transaction(&tx("buy", 2, -2.0));
        tracker.on_transaction(&tx("buy", 3, -2.0));

        assert_eq!(
            tracker.on_transaction(&tx("sell", 1, 3.9)),
            outcome("1", true)
        );
        assert_eq!(
            tracker.on_transaction(&tx("sell", 2, 1.2)),
            outcome("2", false),
            "an early sell at a loss"
        );
        assert_eq!(
            tracker.on_transaction(&tx("sell", 3, 2.0)),
            outcome("3", false),
            "a tie is a loss"
        );
    }

    #[test]
    fn amounts_may_be_strings() {
        let mut tracker = MasterTracker::default();
        tracker.on_transaction(&json!({"action": "buy", "contract_id": "9", "amount": "-1.00"}));
        assert_eq!(
            tracker
                .on_transaction(&json!({"action": "sell", "contract_id": "9", "amount": "1.95"})),
            outcome("9", true)
        );
    }

    #[test]
    fn a_sell_with_an_unknown_buy_asks_for_the_contract() {
        let mut tracker = MasterTracker::default();
        assert_eq!(
            tracker.on_transaction(&tx("sell", 5, 3.0)),
            Some(MasterEvent::NeedsContract {
                contract_id: "5".into()
            })
        );

        let sold = json!({"contract_id": 5, "is_sold": 1, "profit": "-1.00", "buy_price": "1.00", "sell_price": "0"});
        assert_eq!(tracker.outcome_from_contract(&sold), outcome("5", false));
    }

    #[test]
    fn contract_profit_waits_for_the_sale() {
        assert_eq!(
            contract_profit(&json!({"is_sold": 0, "profit": "1.00"})),
            None
        );
        assert_eq!(
            contract_profit(&json!({"is_sold": 1, "profit": "0.95"})),
            Some(0.95)
        );
        assert_eq!(
            contract_profit(&json!({"is_sold": "1", "buy_price": "1.00", "sell_price": "1.95"})),
            Some(0.95)
        );
        assert_eq!(contract_profit(&json!({"is_sold": 1})), None);
    }

    #[test]
    fn each_contract_is_scored_once() {
        let mut tracker = MasterTracker::default();
        tracker.on_transaction(&tx("buy", 1, -1.0));
        assert_eq!(
            tracker.on_transaction(&tx("sell", 1, 2.0)),
            outcome("1", true)
        );

        let sold = json!({"contract_id": 1, "is_sold": 1, "profit": 1.0});
        assert_eq!(tracker.outcome_from_contract(&sold), None);
        assert_eq!(tracker.on_transaction(&tx("sell", 1, 2.0)), None);
    }

    #[test]
    fn backfill_rows_score_once_alongside_the_stream() {
        let mut tracker = MasterTracker::default();
        tracker.on_transaction(&tx("buy", 1, -1.0));
        assert_eq!(
            tracker.on_transaction(&tx("sell", 1, 2.0)),
            outcome("1", true)
        );

        let rows = [
            json!({"contract_id": 1, "buy_price": "1.00", "sell_price": "2.00"}),
            json!({"contract_id": 2, "buy_price": "1.00", "sell_price": "0.00"}),
        ];
        assert_eq!(
            tracker.outcome_from_row(&rows[0]),
            None,
            "already scored live"
        );
        assert_eq!(tracker.outcome_from_row(&rows[1]), outcome("2", false));
    }

    #[test]
    fn ignores_deposits_and_buys_without_ids() {
        let mut tracker = MasterTracker::default();
        assert_eq!(
            tracker.on_transaction(&json!({"action": "deposit", "amount": 10})),
            None
        );
        assert_eq!(
            tracker.on_transaction(&json!({"action": "buy", "amount": -1})),
            None
        );
    }
}
