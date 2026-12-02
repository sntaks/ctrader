//! Port of Laravel's `MasterContractParser`: turn a master buy plus its contract details into the
//! exact parameters a follower needs to buy the same contract. Never guesses: anything missing,
//! ambiguous or unsupported is rejected, so a copy is skipped rather than placed wrong.

use serde_json::{Value, json};

use crate::deriv::messages::number;

pub const COPYABLE_CONTRACT_TYPES: [&str; 16] = [
    "CALL",
    "PUT",
    "CALLE",
    "PUTE",
    "DIGITMATCH",
    "DIGITDIFF",
    "DIGITOVER",
    "DIGITUNDER",
    "DIGITEVEN",
    "DIGITODD",
    "ONETOUCH",
    "NOTOUCH",
    "EXPIRYRANGE",
    "EXPIRYMISS",
    "RANGE",
    "UPORDOWN",
];

const RISE_FALL_TYPES: [&str; 4] = ["CALL", "PUT", "CALLE", "PUTE"];
/// The barrier is the predicted last digit.
const DIGIT_BARRIER_TYPES: [&str; 4] = ["DIGITMATCH", "DIGITDIFF", "DIGITOVER", "DIGITUNDER"];
const TOUCH_TYPES: [&str; 2] = ["ONETOUCH", "NOTOUCH"];
const DOUBLE_BARRIER_TYPES: [&str; 4] = ["EXPIRYRANGE", "EXPIRYMISS", "RANGE", "UPORDOWN"];
/// Shortcode barrier token for a zero relative barrier: Rise/Fall rather than Higher/Lower.
const RISE_FALL_SHORTCODE_BARRIER: &str = "S0P";
/// Largest unit first.
const SECONDS_PER_UNIT: [(&str, i64); 3] = [("d", 86_400), ("h", 3_600), ("m", 60)];

#[derive(Debug, Clone, PartialEq)]
pub struct CopyContract {
    pub contract_id: String,
    pub transaction_id: Option<String>,
    pub symbol: String,
    pub contract_type: String,
    pub duration: u32,
    pub duration_unit: String,
    pub barrier: Option<String>,
    pub barrier2: Option<String>,
    pub buy_price: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct Uncopyable(pub String);

impl CopyContract {
    /// `transaction` is the master's `transaction` stream payload (action = buy); `contract` is the
    /// `proposal_open_contract` payload for the same contract.
    pub fn parse(transaction: &Value, contract: &Value) -> Result<Self, Uncopyable> {
        let contract_id = first_filled(&[&contract["contract_id"], &transaction["contract_id"]])
            .ok_or_else(|| Uncopyable("Missing contract_id.".into()))?;

        let symbol = first_filled(&[
            &contract["underlying_symbol"],
            &contract["underlying"],
            &transaction["underlying_symbol"],
            &transaction["symbol"],
            &transaction["underlying"],
        ])
        .ok_or_else(|| Uncopyable(format!("Missing symbol for contract #{contract_id}.")))?;

        let contract_type =
            first_filled(&[&contract["contract_type"], &transaction["contract_type"]])
                .filter(|t| COPYABLE_CONTRACT_TYPES.contains(&t.as_str()))
                .ok_or_else(|| {
                    let shown = first_filled(&[&contract["contract_type"]])
                        .unwrap_or_else(|| "unknown".into());
                    Uncopyable(format!(
                        "Contract type {shown} is not copyable (contract #{contract_id})."
                    ))
                })?;

        let (duration, duration_unit) = duration(contract, &contract_id)?;
        let (barrier, barrier2) = barriers(&contract_type, transaction, contract, &contract_id)?;

        Ok(Self {
            transaction_id: first_filled(&[&transaction["transaction_id"]]),
            buy_price: number(&contract["buy_price"])
                .or_else(|| number(&transaction["amount"]).map(f64::abs)),
            contract_id,
            symbol,
            contract_type,
            duration,
            duration_unit,
            barrier,
            barrier2,
        })
    }

    /// The `proposal` request for a follower buy at `stake`. Barriers are sent only when set.
    pub fn proposal_request(&self, stake: f64, currency: &str) -> Value {
        let mut proposal = json!({
            "proposal": 1,
            "amount": stake,
            "basis": "stake",
            "contract_type": self.contract_type,
            "currency": currency,
            "duration": self.duration,
            "duration_unit": self.duration_unit,
            "underlying_symbol": self.symbol,
        });

        for (key, value) in [("barrier", &self.barrier), ("barrier2", &self.barrier2)] {
            if let Some(value) = value {
                proposal[key] = json!(value);
            }
        }

        proposal
    }
}

fn duration(contract: &Value, contract_id: &str) -> Result<(u32, String), Uncopyable> {
    let positive = |v: &Value| number(v).filter(|n| *n > 0.0).map(|n| n as u32);

    if let (Some(unit), Some(duration)) = (
        first_filled(&[&contract["duration_unit"]]),
        positive(&contract["duration"]),
    ) {
        return Ok((duration, unit));
    }

    if let Some(ticks) = positive(&contract["tick_count"]) {
        return Ok((ticks, "t".into()));
    }

    if let (Some(start), Some(expiry)) = (
        number(&contract["date_start"]),
        number(&contract["date_expiry"]),
    ) {
        let seconds = expiry as i64 - start as i64;

        if seconds <= 0 {
            return Err(Uncopyable(format!(
                "Contract #{contract_id} expires before it starts."
            )));
        }

        for (unit, unit_seconds) in SECONDS_PER_UNIT {
            if seconds % unit_seconds == 0 {
                return Ok(((seconds / unit_seconds) as u32, unit.into()));
            }
        }

        return Ok((seconds as u32, "s".into()));
    }

    Err(Uncopyable(format!(
        "Cannot determine duration for contract #{contract_id}."
    )))
}

fn barriers(
    contract_type: &str,
    transaction: &Value,
    contract: &Value,
    contract_id: &str,
) -> Result<(Option<String>, Option<String>), Uncopyable> {
    let barrier = first_filled(&[&contract["barrier"], &transaction["barrier"]]);
    let entry_spot = first_filled(&[&contract["entry_spot"], &contract["entry_tick"]]);
    let missing = || {
        Uncopyable(format!(
            "{contract_type} contract #{contract_id} has no barrier."
        ))
    };

    if DIGIT_BARRIER_TYPES.contains(&contract_type) {
        return Ok((Some(barrier.ok_or_else(missing)?), None));
    }

    if TOUCH_TYPES.contains(&contract_type) {
        let barrier = barrier.ok_or_else(missing)?;
        return Ok((
            Some(relative_barrier(
                &barrier,
                entry_spot.as_deref(),
                contract_id,
            )?),
            None,
        ));
    }

    if DOUBLE_BARRIER_TYPES.contains(&contract_type) {
        let high = first_filled(&[&contract["high_barrier"], &transaction["high_barrier"]]);
        let low = first_filled(&[&contract["low_barrier"], &transaction["low_barrier"]]);
        let (Some(high), Some(low)) = (high, low) else {
            return Err(Uncopyable(format!(
                "{contract_type} contract #{contract_id} is missing a barrier."
            )));
        };

        return Ok((
            Some(relative_barrier(&high, entry_spot.as_deref(), contract_id)?),
            Some(relative_barrier(&low, entry_spot.as_deref(), contract_id)?),
        ));
    }

    if RISE_FALL_TYPES.contains(&contract_type)
        && !is_rise_fall(contract, barrier.as_deref(), entry_spot.as_deref())
    {
        return Err(Uncopyable(format!(
            "Contract #{contract_id} is not provably Rise/Fall (Higher/Lower is not supported)."
        )));
    }

    Ok((None, None))
}

/// Rise/Fall and Higher/Lower share contract types. Prove Rise/Fall from the shortcode's zero relative
/// barrier, or else from a barrier equal to the entry spot; anything else is rejected.
fn is_rise_fall(contract: &Value, barrier: Option<&str>, entry_spot: Option<&str>) -> bool {
    if let Some(shortcode) = first_filled(&[&contract["shortcode"]]) {
        return shortcode_barrier(&shortcode) == Some(RISE_FALL_SHORTCODE_BARRIER);
    }

    match (barrier.and_then(parse_f64), entry_spot.and_then(parse_f64)) {
        (Some(barrier), Some(entry)) => barrier == entry,
        _ => false,
    }
}

/// Contract details may report barriers as absolute prices. A follower buys later at a different
/// spot, so convert to the master's offset from entry (e.g. "+0.50").
fn relative_barrier(
    barrier: &str,
    entry_spot: Option<&str>,
    contract_id: &str,
) -> Result<String, Uncopyable> {
    if barrier.starts_with('+') || barrier.starts_with('-') {
        return Ok(barrier.to_string());
    }

    let (Some(absolute), Some(entry)) = (parse_f64(barrier), entry_spot.and_then(parse_f64)) else {
        return Err(Uncopyable(format!(
            "Cannot derive a relative barrier for contract #{contract_id} without an entry spot."
        )));
    };

    let decimals = decimal_places(barrier).max(entry_spot.map(decimal_places).unwrap_or(0));
    let factor = 10f64.powi(decimals as i32);
    let offset = ((absolute - entry) * factor).round() / factor;

    Ok(format!("{offset:+.decimals$}"))
}

fn decimal_places(number: &str) -> usize {
    number
        .find('.')
        .map(|dot| number.len() - dot - 1)
        .unwrap_or(0)
}

/// Shortcodes end in `_{barrier}_{barrier2}`; symbols may contain underscores, so read from the end.
fn shortcode_barrier(shortcode: &str) -> Option<&str> {
    let parts: Vec<&str> = shortcode.split('_').collect();
    (parts.len() >= 2).then(|| parts[parts.len() - 2])
}

fn parse_f64(text: &str) -> Option<f64> {
    text.trim().parse().ok()
}

fn first_filled(values: &[&Value]) -> Option<String> {
    values.iter().find_map(|value| match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buy() -> Value {
        json!({"action": "buy", "contract_id": 123, "transaction_id": 456, "amount": -2.5})
    }

    const RISE_FALL: &str = "CALL_R_50_19.54_1700000000_5T_S0P_0";

    fn merge(base: Value, extra: Value) -> Value {
        let mut base = base;
        for (k, v) in extra.as_object().unwrap() {
            base[k] = v.clone();
        }
        base
    }

    fn parse(contract: Value) -> Result<CopyContract, Uncopyable> {
        CopyContract::parse(&buy(), &contract)
    }

    #[test]
    fn parses_a_tick_digit_contract() {
        let trade = parse(json!({"contract_type": "DIGITOVER", "underlying": "R_50", "tick_count": 5, "barrier": "3"})).unwrap();

        assert_eq!(
            trade,
            CopyContract {
                contract_id: "123".into(),
                transaction_id: Some("456".into()),
                symbol: "R_50".into(),
                contract_type: "DIGITOVER".into(),
                duration: 5,
                duration_unit: "t".into(),
                barrier: Some("3".into()),
                barrier2: None,
                buy_price: Some(2.5),
            }
        );
    }

    #[test]
    fn prefers_underlying_symbol_then_falls_back_to_the_transaction() {
        let tx = merge(buy(), json!({"symbol": "R_50"}));
        let trade = CopyContract::parse(
            &tx,
            &json!({"contract_type": "DIGITEVEN", "underlying_symbol": "R_100", "tick_count": 1}),
        )
        .unwrap();
        assert_eq!(trade.symbol, "R_100");

        let tx = merge(buy(), json!({"symbol": "R_75"}));
        let trade =
            CopyContract::parse(&tx, &json!({"contract_type": "DIGITODD", "tick_count": 1}))
                .unwrap();
        assert_eq!(trade.symbol, "R_75");
    }

    #[test]
    fn derives_the_largest_whole_unit_from_the_expiry_window() {
        for (seconds, duration, unit) in [
            (300, 5, "m"),
            (45, 45, "s"),
            (7200, 2, "h"),
            (172_800, 2, "d"),
        ] {
            let trade = parse(json!({
                "shortcode": RISE_FALL, "contract_type": "PUT", "underlying": "R_50",
                "date_start": 1_700_000_000, "date_expiry": 1_700_000_000 + seconds,
            }))
            .unwrap();
            assert_eq!(
                (trade.duration, trade.duration_unit.as_str()),
                (duration, unit),
                "{seconds}s"
            );
        }
    }

    #[test]
    fn dates_may_arrive_as_strings() {
        let trade = parse(json!({
            "shortcode": RISE_FALL, "contract_type": "CALL", "underlying_symbol": "R_50",
            "date_start": "1700000000", "date_expiry": "1700000060",
        }))
        .unwrap();
        assert_eq!((trade.duration, trade.duration_unit.as_str()), (1, "m"));
    }

    #[test]
    fn uses_explicit_duration_fields_when_present() {
        let trade = parse(json!({
            "shortcode": RISE_FALL, "contract_type": "CALL", "underlying": "R_50",
            "duration": 3, "duration_unit": "s", "tick_count": 9,
        }))
        .unwrap();
        assert_eq!((trade.duration, trade.duration_unit.as_str()), (3, "s"));
    }

    #[test]
    fn drops_the_entry_spot_barrier_on_rise_fall() {
        let trade = parse(json!({
            "contract_type": "CALL", "underlying": "R_50", "tick_count": 5,
            "barrier": "1234.56", "shortcode": RISE_FALL,
        }))
        .unwrap();
        assert_eq!((trade.barrier, trade.barrier2), (None, None));
    }

    #[test]
    fn rejects_higher_lower() {
        let result = parse(json!({
            "contract_type": "CALL", "underlying": "R_50", "tick_count": 5,
            "barrier": "1234.56", "shortcode": "CALL_R_50_19.54_1700000000_5T_S10P_0",
        }));
        assert!(result.is_err());
    }

    #[test]
    fn accepts_rise_fall_without_shortcode_when_the_barrier_is_the_entry_spot() {
        let trade = parse(json!({
            "contract_type": "PUT", "underlying": "R_50", "tick_count": 5,
            "barrier": "1234.56", "entry_spot": "1234.56",
        }))
        .unwrap();
        assert_eq!(trade.barrier, None);
    }

    #[test]
    fn rejects_call_put_without_proof_of_rise_fall() {
        for extra in [
            json!({}),
            json!({"barrier": "1234.56"}),
            json!({"barrier": "1235.06", "entry_spot": "1234.56"}),
        ] {
            let contract = merge(
                json!({"contract_type": "CALL", "underlying": "R_50", "tick_count": 5}),
                extra.clone(),
            );
            assert!(parse(contract).is_err(), "{extra}");
        }
    }

    #[test]
    fn derives_relative_barriers_from_absolute_ones() {
        let touch = parse(json!({
            "contract_type": "ONETOUCH", "underlying": "R_50", "tick_count": 5,
            "barrier": "1234.56", "entry_spot": "1234.06",
        }))
        .unwrap();
        assert_eq!(touch.barrier.as_deref(), Some("+0.50"));

        let range = parse(json!({
            "contract_type": "RANGE", "underlying": "R_50", "tick_count": 5,
            "high_barrier": "101.250", "low_barrier": "99.5", "entry_tick": "100.000",
        }))
        .unwrap();
        assert_eq!(range.barrier.as_deref(), Some("+1.250"));
        assert_eq!(range.barrier2.as_deref(), Some("-0.500"));

        let numeric = parse(json!({
            "contract_type": "NOTOUCH", "underlying": "R_50", "tick_count": 5,
            "barrier": "99.25", "entry_spot": 100,
        }))
        .unwrap();
        assert_eq!(numeric.barrier.as_deref(), Some("-0.75"));
    }

    #[test]
    fn rejects_an_absolute_touch_barrier_without_an_entry_spot() {
        assert!(parse(json!({"contract_type": "NOTOUCH", "underlying": "R_50", "tick_count": 5, "barrier": "1234.56"})).is_err());
    }

    #[test]
    fn keeps_relative_barriers() {
        let range = parse(json!({
            "contract_type": "EXPIRYRANGE", "underlying": "R_50",
            "date_start": 1_700_000_000, "date_expiry": 1_700_000_120,
            "high_barrier": "+1.2", "low_barrier": "-1.2",
        }))
        .unwrap();
        assert_eq!(
            (range.barrier.as_deref(), range.barrier2.as_deref()),
            (Some("+1.2"), Some("-1.2"))
        );

        let touch = parse(json!({"contract_type": "ONETOUCH", "underlying": "R_50", "tick_count": 5, "barrier": "+0.5"})).unwrap();
        assert_eq!(touch.barrier.as_deref(), Some("+0.5"));
    }

    #[test]
    fn buy_price_prefers_the_contract_then_the_transaction_amount() {
        let from_tx =
            parse(json!({"contract_type": "DIGITEVEN", "underlying": "R_50", "tick_count": 1}))
                .unwrap();
        assert_eq!(from_tx.buy_price, Some(2.5));

        let from_contract =
            parse(json!({"contract_type": "DIGITEVEN", "underlying": "R_50", "tick_count": 1, "buy_price": "3.10"})).unwrap();
        assert_eq!(from_contract.buy_price, Some(3.1));
    }

    #[test]
    fn rejects_uncopyable_input() {
        let cases = [
            (
                "missing symbol",
                json!({"contract_id": 1}),
                json!({"contract_type": "DIGITEVEN", "tick_count": 1}),
            ),
            (
                "multiplier",
                json!({"contract_id": 1}),
                json!({"contract_type": "MULTUP", "underlying": "R_50", "tick_count": 1}),
            ),
            (
                "accumulator",
                json!({"contract_id": 1}),
                json!({"contract_type": "ACCU", "underlying": "R_50", "tick_count": 1}),
            ),
            (
                "missing type",
                json!({"contract_id": 1}),
                json!({"underlying": "R_50", "tick_count": 1}),
            ),
            (
                "digit match without barrier",
                json!({"contract_id": 1}),
                json!({"contract_type": "DIGITMATCH", "underlying": "R_50", "tick_count": 1}),
            ),
            (
                "touch without barrier",
                json!({"contract_id": 1}),
                json!({"contract_type": "NOTOUCH", "underlying": "R_50", "tick_count": 1}),
            ),
            (
                "range without low barrier",
                json!({"contract_id": 1}),
                json!({"contract_type": "RANGE", "underlying": "R_50", "tick_count": 1, "high_barrier": "+1"}),
            ),
            (
                "no duration",
                json!({"contract_id": 1}),
                json!({"contract_type": "DIGITEVEN", "underlying": "R_50"}),
            ),
            (
                "expiry before start",
                json!({"contract_id": 1}),
                json!({"contract_type": "DIGITEVEN", "underlying": "R_50", "date_start": 100, "date_expiry": 100}),
            ),
            (
                "missing contract id",
                json!({}),
                json!({"contract_type": "DIGITEVEN", "underlying": "R_50", "tick_count": 1}),
            ),
        ];

        for (name, transaction, contract) in cases {
            assert!(
                CopyContract::parse(&transaction, &contract).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn builds_the_follower_proposal() {
        let digit = parse(json!({"contract_type": "DIGITOVER", "underlying_symbol": "R_50", "tick_count": 5, "barrier": "3"})).unwrap();
        assert_eq!(
            digit.proposal_request(1.5, "USD"),
            json!({
                "proposal": 1, "amount": 1.5, "basis": "stake", "contract_type": "DIGITOVER", "currency": "USD",
                "duration": 5, "duration_unit": "t", "underlying_symbol": "R_50", "barrier": "3",
            })
        );

        let rise = parse(json!({"contract_type": "CALL", "underlying_symbol": "R_50", "tick_count": 5, "shortcode": RISE_FALL})).unwrap();
        let request = rise.proposal_request(1.0, "USD");
        assert!(request.get("barrier").is_none() && request.get("barrier2").is_none());
    }
}
