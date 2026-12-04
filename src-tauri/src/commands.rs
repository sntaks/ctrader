use serde::Serialize;
use specta::Type;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use crate::bridge::QuitFlags;
use crate::connections::Connections;
use crate::deriv::{Account, DerivError};
use crate::engine::runner::{EngineHandle, EngineSnapshot, MatchRecord, StartError};
use crate::engine::session::{FieldError, SessionSettings};
use crate::events::{ConnectionState, ConnectionStatus};
use crate::role::Role;
use crate::recovery::now_millis;
use crate::store::db::{DashboardSummary, History};
use crate::store::settings;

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
    /// Per-field problems, for the settings form.
    pub fields: Vec<FieldError>,
}

impl UiError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            fields: Vec::new(),
        }
    }
}

impl From<DerivError> for UiError {
    fn from(error: DerivError) -> Self {
        Self::new(error.code(), error.to_string())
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

#[tauri::command]
#[specta::specta]
pub fn load_settings(app: AppHandle) -> SessionSettings {
    settings::load_session(&app)
}

#[tauri::command]
#[specta::specta]
pub async fn start_session(
    app: AppHandle,
    connections: State<'_, Connections>,
    engine: State<'_, EngineHandle>,
    settings: SessionSettings,
) -> Result<(), UiError> {
    let master = connections.state(Role::Master);
    let follower = connections.state(Role::Follower);

    for state in [&master, &follower] {
        if state.status != ConnectionStatus::Connected {
            return Err(UiError::new(
                "NotConnected",
                format!(
                    "Connect the {} account before starting.",
                    state.role.as_str()
                ),
            ));
        }
    }
    let (Some(master_client), Some(follower_client)) = (
        connections.client(Role::Master),
        connections.client(Role::Follower),
    ) else {
        return Err(UiError::new(
            "NotConnected",
            "Connect both accounts before starting.",
        ));
    };
    let Some(currency) = follower.currency.clone() else {
        return Err(UiError::new(
            "NotConnected",
            "Waiting for the follower balance; try again in a moment.",
        ));
    };

    match engine
        .start(settings.clone(), master_client, follower_client, currency)
        .await
    {
        Ok(()) => {
            if let Err(error) = settings::save_session(&app, &settings) {
                tracing::warn!(%error, "could not save the session settings");
            }
            Ok(())
        }
        Err(StartError::AlreadyRunning) => Err(UiError::new(
            "SessionRunning",
            "A session is already running.",
        )),
        Err(StartError::Storage(message)) => Err(UiError::new(
            "Storage",
            format!("Not started: the trade history could not be saved ({message})."),
        )),
        Err(StartError::InvalidSettings(fields)) => Err(UiError {
            code: "InvalidSettings".into(),
            message: fields
                .iter()
                .map(|f| f.message.as_str())
                .collect::<Vec<_>>()
                .join(" "),
            fields,
        }),
    }
}

#[tauri::command]
#[specta::specta]
pub fn stop_session(engine: State<'_, EngineHandle>) {
    engine.stop();
}

#[tauri::command]
#[specta::specta]
pub async fn pause(engine: State<'_, EngineHandle>) -> Result<(), String> {
    engine.pause();
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn resume(engine: State<'_, EngineHandle>) -> Result<(), String> {
    engine.resume();
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn dashboard_summary(
    history: State<'_, History>,
    follower_account: String,
) -> Result<DashboardSummary, String> {
    history
        .summary(&follower_account, now_millis(), 10)
        .map_err(|e| format!("could not read the history: {e}"))
}

#[tauri::command]
#[specta::specta]
pub async fn engine_state(
    engine: State<'_, EngineHandle>,
) -> Result<Option<EngineSnapshot>, UiError> {
    Ok(engine.snapshot().await)
}

#[tauri::command]
#[specta::specta]
pub fn match_history(history: State<'_, History>) -> Result<Vec<MatchRecord>, UiError> {
    history
        .recent_matches(500)
        .map_err(|e| UiError::new("Storage", format!("Could not read the trade history: {e}")))
}

/// Ask where to save, then write every copied trade there. `None` when the user cancels.
#[tauri::command]
#[specta::specta]
pub async fn export_csv(
    app: AppHandle,
    history: State<'_, History>,
) -> Result<Option<u32>, UiError> {
    let (reply, chosen) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Export trade history")
        .add_filter("CSV", &["csv"])
        .set_file_name("deriv-copy-trades.csv")
        .save_file(move |path| {
            let _ = reply.send(path);
        });
    let Some(path) = chosen.await.ok().flatten() else {
        return Ok(None);
    };
    let path = path
        .into_path()
        .map_err(|e| UiError::new("Export", format!("Could not use that location: {e}")))?;

    let history = history.inner().clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<u32, String> {
        let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let mut out = std::io::BufWriter::new(file);
        let count = history.export_csv(&mut out)?;
        std::io::Write::flush(&mut out).map_err(|e| e.to_string())?;
        Ok(count as u32)
    })
    .await
    .map_err(|e| UiError::new("Export", e.to_string()))?
    .map(Some)
    .map_err(|e| UiError::new("Export", format!("Could not write the file: {e}")))
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub struct SymbolInfo {
    pub symbol: String,
    pub name: String,
    pub market: String,
    pub submarket: String,
    pub open: bool,
}

/// Symbols Deriv offers right now (for the market filter), by market then name.
#[tauri::command]
#[specta::specta]
pub async fn active_symbols(
    connections: State<'_, Connections>,
) -> Result<Vec<SymbolInfo>, UiError> {
    let client = connections
        .client(Role::Master)
        .or_else(|| connections.client(Role::Follower))
        .ok_or_else(|| {
            UiError::new(
                "NotConnected",
                "Connect an account to load the symbol list.",
            )
        })?;

    let response = client.request(json!({"active_symbols": "brief"})).await?;
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_string();
    let flag =
        |row: &Value, key: &str| row[key].as_i64() == Some(1) || row[key].as_bool() == Some(true);

    let mut symbols: Vec<SymbolInfo> = response["active_symbols"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter(|row| !flag(row, "is_trading_suspended"))
        .map(|row| SymbolInfo {
            symbol: text(row, "underlying_symbol"),
            name: text(row, "underlying_symbol_name"),
            market: text(row, "market"),
            submarket: text(row, "submarket"),
            open: flag(row, "exchange_is_open"),
        })
        .filter(|s| !s.symbol.is_empty())
        .collect();
    symbols.sort_by(|a, b| (&a.market, &a.name).cmp(&(&b.market, &b.name)));

    Ok(symbols)
}

/// Close now, whatever is running. An open contract still settles on Deriv.
#[tauri::command]
#[specta::specta]
pub fn quit_now(app: AppHandle, quit: State<'_, Arc<QuitFlags>>) {
    quit.allow_close.store(true, Ordering::SeqCst);
    app.exit(0);
}

/// Stop the session and close once the open trade (if any) has settled.
#[tauri::command]
#[specta::specta]
pub fn stop_and_quit(
    app: AppHandle,
    engine: State<'_, EngineHandle>,
    quit: State<'_, Arc<QuitFlags>>,
) {
    quit.quit_when_idle.store(true, Ordering::SeqCst);
    engine.stop();
    if !engine.is_running() {
        app.exit(0);
    }
}
