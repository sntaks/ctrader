//! Non-secret settings, persisted with tauri-plugin-store.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Runtime};
use tauri_plugin_store::StoreExt;

use crate::role::Role;

const FILE: &str = "settings.json";
const ACCOUNTS_KEY: &str = "accounts";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct AccountSelection {
    pub master: Option<String>,
    pub follower: Option<String>,
}

impl AccountSelection {
    pub fn get(&self, role: Role) -> Option<&str> {
        match role {
            Role::Master => self.master.as_deref(),
            Role::Follower => self.follower.as_deref(),
        }
    }

    pub fn set(&mut self, role: Role, account_id: Option<String>) {
        match role {
            Role::Master => self.master = account_id,
            Role::Follower => self.follower = account_id,
        }
    }
}

pub fn load_accounts<R: Runtime>(app: &AppHandle<R>) -> AccountSelection {
    app.store(FILE)
        .ok()
        .and_then(|store| store.get(ACCOUNTS_KEY))
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub fn save_accounts<R: Runtime>(
    app: &AppHandle<R>,
    accounts: &AccountSelection,
) -> Result<(), String> {
    let store = app.store(FILE).map_err(|e| e.to_string())?;
    store.set(
        ACCOUNTS_KEY,
        serde_json::to_value(accounts).map_err(|e| e.to_string())?,
    );
    store.save().map_err(|e| e.to_string())
}
