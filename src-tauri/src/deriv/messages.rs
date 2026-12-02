//! Helpers for Deriv JSON: money and flags arrive as numbers or strings depending on the endpoint.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::DerivError;

/// Parse a number that Deriv may send as `1.5` or `"1.5"`.
pub fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn de_opt_number<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<f64>, D::Error> {
    Ok(Option::<Value>::deserialize(deserializer)?
        .as_ref()
        .and_then(number))
}

/// The `error` object of a WebSocket response, if any.
pub fn ws_error(message: &Value) -> Option<DerivError> {
    let error = message.get("error")?;
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or("UnknownError");
    let text = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Deriv returned an error.");

    Some(DerivError::from_code(code, text))
}

pub fn msg_type(message: &Value) -> Option<&str> {
    message.get("msg_type").and_then(Value::as_str)
}

pub fn req_id(message: &Value) -> Option<u64> {
    message.get("req_id").and_then(Value::as_u64)
}

/// `{"balance": {"balance": …, "currency": …}}` → (balance, currency).
pub fn balance(message: &Value) -> Option<(f64, String)> {
    let balance = message.get("balance")?;
    let amount = number(balance.get("balance")?)?;
    let currency = balance
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or_default();

    Some((amount, currency.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_come_as_strings_or_numbers() {
        assert_eq!(number(&json!("12.50")), Some(12.5));
        assert_eq!(number(&json!(3)), Some(3.0));
        assert_eq!(number(&json!(null)), None);
        assert_eq!(number(&json!("abc")), None);
    }

    #[test]
    fn reads_balance_and_errors() {
        let msg =
            json!({"msg_type": "balance", "balance": {"balance": "10000.00", "currency": "USD"}});
        assert_eq!(balance(&msg), Some((10000.0, "USD".into())));

        let err =
            json!({"msg_type": "buy", "error": {"code": "InsufficientBalance", "message": "x"}});
        assert_eq!(ws_error(&err).unwrap().code(), "InsufficientBalance");
        assert!(ws_error(&msg).is_none());
    }
}
