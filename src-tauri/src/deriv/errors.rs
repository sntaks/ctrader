use std::time::Duration;

/// Everything that can go wrong talking to Deriv, with a message fit for the UI.
#[derive(Debug, Clone, thiserror::Error, PartialEq)]
pub enum DerivError {
    #[error(
        "Deriv did not accept this token. Check it and try again — tokens made for Deriv's old API no longer work here."
    )]
    InvalidToken,
    #[error("This build has no Deriv app ID. Set DERIV_APP_ID when building.")]
    MissingAppId,
    #[error("Deriv rate limit reached — try again shortly.")]
    RateLimited { retry_after: Option<Duration> },
    #[error("Deriv could not be reached: {0}")]
    Network(String),
    #[error("The connection to Deriv dropped before Deriv answered.")]
    Disconnected,
    #[error("Deriv did not answer in time.")]
    Timeout,
    #[error("{message}")]
    Api { code: String, message: String },
}

impl DerivError {
    /// Build from a Deriv error `code` and `message` (REST `errors[0]` or WebSocket `error`).
    pub fn from_code(code: &str, message: &str) -> Self {
        let friendly = match code {
            "InvalidToken" | "Unauthorized" | "UnauthorizedAccess" | "AuthorizationRequired" => {
                return Self::InvalidToken;
            }
            "RateLimit" => return Self::RateLimited { retry_after: None },
            "InsufficientBalance" => {
                "The follower account does not have enough balance for this stake."
            }
            "MarketIsClosed" => "This market is closed right now.",
            "PermissionDenied" | "AccessDenied" => {
                "This token lacks a permission the app needs. Create a token with the Trade scope."
            }
            "AccountNotFound" => "Deriv could not find that account for this token.",
            _ => message,
        };

        Self::Api {
            code: code.to_string(),
            message: friendly.to_string(),
        }
    }

    pub fn code(&self) -> &str {
        match self {
            Self::InvalidToken => "InvalidToken",
            Self::MissingAppId => "MissingAppId",
            Self::RateLimited { .. } => "RateLimit",
            Self::Network(_) => "Network",
            Self::Disconnected => "Disconnected",
            Self::Timeout => "Timeout",
            Self::Api { code, .. } => code,
        }
    }

    /// Whether retrying (after a delay) can help.
    pub fn is_retryable(&self) -> bool {
        !matches!(self, Self::InvalidToken | Self::MissingAppId)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_codes_become_invalid_token() {
        for code in ["InvalidToken", "Unauthorized", "AuthorizationRequired"] {
            assert_eq!(DerivError::from_code(code, "x"), DerivError::InvalidToken);
        }
        assert!(!DerivError::InvalidToken.is_retryable());
    }

    #[test]
    fn unknown_codes_keep_deriv_message() {
        let error = DerivError::from_code("SomethingNew", "Deriv says no");
        assert_eq!(error.to_string(), "Deriv says no");
        assert_eq!(error.code(), "SomethingNew");
        assert!(error.is_retryable());
    }
}
