//! Owns the master and follower Deriv connections and mirrors their state to the UI.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;
use tauri::AppHandle;
use tauri_specta::Event;

use crate::deriv::messages::{balance, msg_type};
use crate::deriv::{Account, ClientConfig, ClientEvent, ClientHandle, DerivError, RestClient};
use crate::engine::runner::EngineHandle;
use crate::events::{ConnectionChanged, ConnectionState, ConnectionStatus};
use crate::role::Role;
use crate::store::secrets::{TokenStore, mask};
use crate::store::settings;

struct Slot {
    generation: u64,
    state: ConnectionState,
    client: Option<ClientHandle>,
}

/// Called each time the follower connection is (re)established.
pub type OnFollowerConnected = Arc<dyn Fn(ClientHandle) + Send + Sync>;

pub struct Connections {
    rest: RestClient,
    tokens: Arc<dyn TokenStore>,
    slots: Arc<Mutex<HashMap<Role, Slot>>>,
    engine: EngineHandle,
    on_follower_connected: OnFollowerConnected,
}

impl Connections {
    pub fn new(
        rest: RestClient,
        tokens: Arc<dyn TokenStore>,
        engine: EngineHandle,
        on_follower_connected: OnFollowerConnected,
    ) -> Self {
        let slots = Role::ALL
            .into_iter()
            .map(|role| {
                (
                    role,
                    Slot {
                        generation: 0,
                        state: ConnectionState::new(role),
                        client: None,
                    },
                )
            })
            .collect();

        Self {
            rest,
            tokens,
            slots: Arc::new(Mutex::new(slots)),
            engine,
            on_follower_connected,
        }
    }

    pub fn state(&self, role: Role) -> ConnectionState {
        self.slots.lock().unwrap()[&role].state.clone()
    }

    pub fn client(&self, role: Role) -> Option<ClientHandle> {
        self.slots.lock().unwrap()[&role].client.clone()
    }

    fn ensure_idle(&self) -> Result<(), DerivError> {
        if self.engine.is_running() {
            return Err(DerivError::Api {
                code: "SessionRunning".into(),
                message: "Stop the session to change tokens or accounts.".into(),
            });
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Vec<ConnectionState> {
        let slots = self.slots.lock().unwrap();
        Role::ALL
            .iter()
            .map(|role| slots[role].state.clone())
            .collect()
    }

    /// Reconnect every role that has a saved token and account.
    pub async fn restore(&self, app: &AppHandle) {
        for role in Role::ALL {
            if let Err(error) = self.connect(app, role).await {
                tracing::warn!(role = role.as_str(), %error, "could not restore connection");
            }
        }
    }

    /// Check the token with Deriv, then keep it in the keychain. Returns the token's accounts.
    pub async fn save_token(
        &self,
        app: &AppHandle,
        role: Role,
        token: &str,
    ) -> Result<Vec<Account>, DerivError> {
        self.ensure_idle()?;
        let token = token.trim();
        let accounts = self.rest.accounts(token).await?;

        self.tokens.set(role, token).map_err(keychain_error)?;

        let mut selection = settings::load_accounts(app);
        let selected_still_valid = selection
            .get(role)
            .is_some_and(|id| accounts.iter().any(|a| a.account_id == id));

        if !selected_still_valid {
            let other = selection.get(role.other()).map(str::to_string);
            let candidates: Vec<&Account> = accounts
                .iter()
                .filter(|a| Some(&a.account_id) != other.as_ref())
                .collect();
            let only = (candidates.len() == 1).then(|| candidates[0].account_id.clone());
            selection.set(role, only);
            settings::save_accounts(app, &selection).map_err(keychain_error)?;
        }

        self.connect(app, role).await?;

        Ok(accounts)
    }

    pub async fn clear_token(&self, app: &AppHandle, role: Role) -> Result<(), DerivError> {
        self.ensure_idle()?;
        self.tokens.delete(role).map_err(keychain_error)?;

        let mut selection = settings::load_accounts(app);
        selection.set(role, None);
        settings::save_accounts(app, &selection).map_err(keychain_error)?;

        self.connect(app, role).await
    }

    pub async fn accounts(&self, role: Role) -> Result<Vec<Account>, DerivError> {
        let token = self.token(role)?.ok_or(DerivError::InvalidToken)?;
        self.rest.accounts(&token).await
    }

    pub async fn select_account(
        &self,
        app: &AppHandle,
        role: Role,
        account_id: String,
    ) -> Result<(), DerivError> {
        self.ensure_idle()?;
        let mut selection = settings::load_accounts(app);

        if selection.get(role.other()) == Some(account_id.as_str()) {
            return Err(DerivError::Api {
                code: "SameAccount".into(),
                message: "Master and follower must be different accounts.".into(),
            });
        }

        let accounts = self.accounts(role).await?;
        if !accounts.iter().any(|a| a.account_id == account_id) {
            return Err(DerivError::from_code("AccountNotFound", ""));
        }

        selection.set(role, Some(account_id));
        settings::save_accounts(app, &selection).map_err(keychain_error)?;

        self.connect(app, role).await
    }

    /// Replace the role's connection with one matching the saved token and account.
    async fn connect(&self, app: &AppHandle, role: Role) -> Result<(), DerivError> {
        let token = self.token(role)?;
        let account_id = settings::load_accounts(app).get(role).map(str::to_string);

        let (old_client, generation) = {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.get_mut(&role).expect("every role has a slot");
            slot.generation += 1;

            let mut state = ConnectionState::new(role);
            state.masked_token = token.as_deref().map(mask);
            state.account_id = account_id.clone();
            state.status = match (&token, &account_id) {
                (None, _) => ConnectionStatus::NoToken,
                (Some(_), None) => ConnectionStatus::NoAccount,
                _ => ConnectionStatus::Connecting,
            };
            slot.state = state.clone();
            let _ = ConnectionChanged(state).emit(app);

            (slot.client.take(), slot.generation)
        };

        if let Some(client) = old_client {
            client.shutdown().await;
        }

        let (Some(token), Some(account_id)) = (token, account_id) else {
            return Ok(());
        };

        let (client, events) = ClientHandle::spawn(
            self.rest.clone(),
            token,
            account_id,
            ClientConfig::default(),
        );
        client
            .subscribe(json!({"balance": 1, "subscribe": 1}))
            .await;
        // The master's trades drive the log; the follower's confirm buys even when a reply is lost.
        client
            .subscribe(json!({"transaction": 1, "subscribe": 1}))
            .await;

        {
            let mut slots = self.slots.lock().unwrap();
            let slot = slots.get_mut(&role).expect("every role has a slot");
            if slot.generation == generation {
                slot.client = Some(client);
            }
        }

        tokio::spawn(forward(
            app.clone(),
            self.slots.clone(),
            self.engine.clone(),
            self.on_follower_connected.clone(),
            role,
            generation,
            events,
        ));

        Ok(())
    }

    fn token(&self, role: Role) -> Result<Option<String>, DerivError> {
        self.tokens.get(role).map_err(keychain_error)
    }
}

/// Turn client events into state changes for the UI, until the client is replaced or stops.
async fn forward(
    app: AppHandle,
    slots: Arc<Mutex<HashMap<Role, Slot>>>,
    engine: EngineHandle,
    on_follower_connected: OnFollowerConnected,
    role: Role,
    generation: u64,
    mut events: tokio::sync::mpsc::Receiver<ClientEvent>,
) {
    while let Some(event) = events.recv().await {
        let mut slots = slots.lock().unwrap();
        let slot = slots.get_mut(&role).expect("every role has a slot");

        if slot.generation != generation {
            return;
        }

        engine.feed(role, event.clone());

        let state = &mut slot.state;
        let changed = match event {
            ClientEvent::Connecting { attempt } => {
                state.status = if attempt > 1 {
                    ConnectionStatus::Reconnecting
                } else {
                    ConnectionStatus::Connecting
                };
                true
            }
            ClientEvent::Connected { is_demo } => {
                state.status = ConnectionStatus::Connected;
                state.is_demo = is_demo.or(state.is_demo);
                state.message = None;
                if role == Role::Follower
                    && let Some(client) = slot.client.clone()
                {
                    on_follower_connected(client);
                }
                true
            }
            ClientEvent::Disconnected { reason, retry_in } => {
                state.status = ConnectionStatus::Reconnecting;
                state.message = Some(format!(
                    "{reason} Retrying in {}s.",
                    retry_in.as_secs().max(1)
                ));
                true
            }
            ClientEvent::Fatal(error) => {
                state.status = ConnectionStatus::Failed;
                state.message = Some(error.to_string());
                slot.client = None;
                true
            }
            ClientEvent::Message(message) => match (msg_type(&message), balance(&message)) {
                (Some("balance"), Some((amount, currency))) => {
                    state.balance = Some(amount);
                    state.currency = Some(currency);
                    true
                }
                _ => false,
            },
        };

        if changed {
            let _ = ConnectionChanged(slot.state.clone()).emit(&app);
        }
    }
}

fn keychain_error(message: String) -> DerivError {
    DerivError::Api {
        code: "Keychain".into(),
        message,
    }
}
