//! Deriv REST: list a token's accounts and get a pre-authenticated WebSocket URL (OTP).

use std::time::Duration;

use reqwest::{Response, StatusCode};
use serde::Deserialize;
use serde_json::Value;

use super::DerivError;
use super::messages::de_opt_number;

pub const PRODUCTION_REST_BASE: &str = "https://api.derivws.com";

#[derive(Debug, Clone)]
pub struct DerivConfig {
    pub rest_base: String,
    pub app_id: Option<String>,
}

impl DerivConfig {
    /// The app ID is baked in at build time; a runtime `DERIV_APP_ID` is accepted for local development.
    pub fn production() -> Self {
        let app_id = option_env!("DERIV_APP_ID")
            .map(str::to_string)
            .or_else(|| std::env::var("DERIV_APP_ID").ok())
            .filter(|id| !id.trim().is_empty());

        Self {
            rest_base: PRODUCTION_REST_BASE.to_string(),
            app_id,
        }
    }
}

/// One Options account under a token. Seen live (2026-12-02): `account_id`, `account_type`, `balance`, `currency`,
/// `group` and `status`, all strings. Deriv does not document the schema, so every field but the ID stays optional.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Account {
    pub account_id: String,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default, deserialize_with = "de_opt_number")]
    pub balance: Option<f64>,
    #[serde(default)]
    pub account_type: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

impl Account {
    pub fn is_active(&self) -> bool {
        self.status.as_deref() != Some("inactive")
    }

    pub fn is_demo(&self) -> Option<bool> {
        match self.account_type.as_deref()? {
            "demo" => Some(true),
            "real" => Some(false),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct RestClient {
    http: reqwest::Client,
    config: DerivConfig,
}

impl RestClient {
    pub fn new(config: DerivConfig) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("HTTP client builds with static settings");

        Self { http, config }
    }

    /// Every account the token can trade on, closed ones left out.
    pub async fn accounts(&self, token: &str) -> Result<Vec<Account>, DerivError> {
        let response = self
            .send(
                self.http
                    .get(self.url(&["trading", "v1", "options", "accounts"])?),
                token,
            )
            .await?;
        let body: Value = response
            .json()
            .await
            .map_err(|e| DerivError::Network(e.to_string()))?;
        let data = body.get("data").cloned().unwrap_or(Value::Array(vec![]));

        log_shape(&data);

        let accounts: Vec<Account> = serde_json::from_value(data).map_err(|e| DerivError::Api {
            code: "UnexpectedResponse".into(),
            message: format!("Deriv returned accounts in an unexpected shape: {e}"),
        })?;

        Ok(accounts.into_iter().filter(Account::is_active).collect())
    }

    /// A single-use WebSocket URL (valid ~120 s) already authenticated for `account_id`.
    pub async fn otp_url(&self, token: &str, account_id: &str) -> Result<String, DerivError> {
        let url = self.url(&["trading", "v1", "options", "accounts", account_id, "otp"])?;
        let response = self.send(self.http.post(url), token).await?;
        let body: Value = response
            .json()
            .await
            .map_err(|e| DerivError::Network(e.to_string()))?;

        body.pointer("/data/url")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| DerivError::Api {
                code: "UnexpectedResponse".into(),
                message: "Deriv returned no WebSocket URL.".into(),
            })
    }

    fn url(&self, segments: &[&str]) -> Result<url::Url, DerivError> {
        let mut url = url::Url::parse(&self.config.rest_base)
            .map_err(|e| DerivError::Network(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| DerivError::Network("invalid REST base URL".into()))?
            .pop_if_empty()
            .extend(segments);

        Ok(url)
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        token: &str,
    ) -> Result<Response, DerivError> {
        let app_id = self
            .config
            .app_id
            .as_deref()
            .ok_or(DerivError::MissingAppId)?;

        let response = request
            .bearer_auth(token)
            .header("Deriv-App-ID", app_id)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| DerivError::Network(e.without_url().to_string()))?;

        if response.status().is_success() {
            return Ok(response);
        }

        Err(error_from(response).await)
    }
}

async fn error_from(response: Response) -> DerivError {
    let status = response.status();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .map(Duration::from_secs);
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let code = body
        .pointer("/errors/0/code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = body
        .pointer("/errors/0/message")
        .and_then(Value::as_str)
        .unwrap_or("Deriv returned an error.");

    match status {
        StatusCode::UNAUTHORIZED => {
            if message.contains("Deriv-App-ID") {
                DerivError::MissingAppId
            } else {
                DerivError::InvalidToken
            }
        }
        StatusCode::TOO_MANY_REQUESTS => DerivError::RateLimited { retry_after },
        _ if code == "RateLimit" => DerivError::RateLimited { retry_after },
        _ if !code.is_empty() => DerivError::from_code(code, message),
        _ => DerivError::Api {
            code: status.as_u16().to_string(),
            message: message.to_string(),
        },
    }
}

/// The accounts schema is undocumented: log its field names and JSON types (never values) to spot changes.
fn log_shape(data: &Value) {
    let Some(first) = data
        .as_array()
        .and_then(|a| a.first())
        .and_then(Value::as_object)
    else {
        return;
    };
    let shape: Vec<String> = first
        .iter()
        .map(|(key, value)| {
            let kind = match value {
                Value::Null => "null",
                Value::Bool(_) => "bool",
                Value::Number(_) => "number",
                Value::String(_) => "string",
                Value::Array(_) => "array",
                Value::Object(_) => "object",
            };
            format!("{key}:{kind}")
        })
        .collect();

    tracing::debug!(shape = %shape.join(","), "Deriv accounts response shape");
}
