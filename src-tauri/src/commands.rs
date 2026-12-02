use serde::Serialize;
use specta::Type;
use tauri::{AppHandle, State};

use crate::connections::Connections;
use crate::deriv::{Account, DerivError};
use crate::events::ConnectionState;
use crate::role::Role;

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct UiError {
    pub code: String,
    pub message: String,
}

impl From<DerivError> for UiError {
    fn from(error: DerivError) -> Self {
        Self {
            code: error.code().to_string(),
            message: error.to_string(),
        }
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub account_id: String,
    pub currency: Option<String>,
    pub balance: Option<f64>,
    pub is_demo: Option<bool>,
}

impl From<Account> for AccountInfo {
    fn from(account: Account) -> Self {
        Self {
            is_demo: account.is_demo(),
            account_id: account.account_id,
            currency: account.currency,
            balance: account.balance,
        }
    }
}

fn infos(accounts: Vec<Account>) -> Vec<AccountInfo> {
    accounts.into_iter().map(AccountInfo::from).collect()
}

#[tauri::command]
#[specta::specta]
pub fn app_info() -> AppInfo {
    AppInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[tauri::command]
#[specta::specta]
pub fn connections(connections: State<'_, Connections>) -> Vec<ConnectionState> {
    connections.snapshot()
}

#[tauri::command]
#[specta::specta]
pub async fn save_token(
    app: AppHandle,
    connections: State<'_, Connections>,
    role: Role,
    token: String,
) -> Result<Vec<AccountInfo>, UiError> {
    Ok(infos(connections.save_token(&app, role, &token).await?))
}

#[tauri::command]
#[specta::specta]
pub async fn clear_token(
    app: AppHandle,
    connections: State<'_, Connections>,
    role: Role,
) -> Result<(), UiError> {
    Ok(connections.clear_token(&app, role).await?)
}

#[tauri::command]
#[specta::specta]
pub async fn list_accounts(
    connections: State<'_, Connections>,
    role: Role,
) -> Result<Vec<AccountInfo>, UiError> {
    Ok(infos(connections.accounts(role).await?))
}

#[tauri::command]
#[specta::specta]
pub async fn select_account(
    app: AppHandle,
    connections: State<'_, Connections>,
    role: Role,
    account_id: String,
) -> Result<(), UiError> {
    Ok(connections.select_account(&app, role, account_id).await?)
}
