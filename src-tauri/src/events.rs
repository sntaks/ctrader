use serde::{Deserialize, Serialize};
use specta::Type;

use crate::engine::runner::{EngineSnapshot, MatchRecord};
use crate::engine::session::{StopReason, Stats};
use crate::role::Role;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub enum ConnectionStatus {
    NoToken,
    NoAccount,
    Connecting,
    Connected,
    Reconnecting,
    Failed,
}

/// Everything the top bar shows for one role.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionState {
    pub role: Role,
    pub status: ConnectionStatus,
    pub masked_token: Option<String>,
    pub account_id: Option<String>,
    pub is_demo: Option<bool>,
    pub currency: Option<String>,
    pub balance: Option<f64>,
    pub message: Option<String>,
}

impl ConnectionState {
    pub fn new(role: Role) -> Self {
        Self {
            role,
            status: ConnectionStatus::NoToken,
            masked_token: None,
            account_id: None,
            is_demo: None,
            currency: None,
            balance: None,
            message: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type, tauri_specta::Event)]
pub struct ConnectionChanged(pub ConnectionState);

#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct EngineChanged(pub EngineSnapshot);

#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct MatchChanged(pub MatchRecord);

/// The window was asked to close while a session runs; the UI asks what to do.
#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct CloseBlocked;

/// A session ended for any reason but the user stopping it.
#[derive(Debug, Clone, Serialize, Type, tauri_specta::Event)]
pub struct SessionStopped {
    pub reason: StopReason,
    pub stats: Stats,
}
