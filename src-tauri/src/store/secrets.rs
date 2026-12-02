//! API tokens live only in the OS keychain. They are never logged or sent back to the UI unmasked.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::role::Role;

const SERVICE: &str = "com.sntaks.derivcopytrader";

pub trait TokenStore: Send + Sync {
    fn get(&self, role: Role) -> Result<Option<String>, String>;
    fn set(&self, role: Role, token: &str) -> Result<(), String>;
    fn delete(&self, role: Role) -> Result<(), String>;
}

pub struct KeyringStore {
    service: &'static str,
}

impl Default for KeyringStore {
    fn default() -> Self {
        Self { service: SERVICE }
    }
}

impl KeyringStore {
    fn entry(&self, role: Role) -> Result<keyring::Entry, String> {
        keyring::Entry::new(self.service, role.as_str())
            .map_err(|e| format!("OS keychain unavailable: {e}"))
    }
}

impl TokenStore for KeyringStore {
    fn get(&self, role: Role) -> Result<Option<String>, String> {
        match self.entry(role)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!(
                "Could not read the token from the OS keychain: {e}"
            )),
        }
    }

    fn set(&self, role: Role, token: &str) -> Result<(), String> {
        self.entry(role)?
            .set_password(token)
            .map_err(|e| format!("Could not save the token to the OS keychain: {e}"))
    }

    fn delete(&self, role: Role) -> Result<(), String> {
        match self.entry(role)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!(
                "Could not remove the token from the OS keychain: {e}"
            )),
        }
    }
}

/// For tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<HashMap<Role, String>>);

impl TokenStore for MemoryStore {
    fn get(&self, role: Role) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(&role).cloned())
    }

    fn set(&self, role: Role, token: &str) -> Result<(), String> {
        self.0.lock().unwrap().insert(role, token.to_string());
        Ok(())
    }

    fn delete(&self, role: Role) -> Result<(), String> {
        self.0.lock().unwrap().remove(&role);
        Ok(())
    }
}

/// What the UI may show of a token: its last four characters.
pub fn mask(token: &str) -> String {
    let tail: String = token
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("••••{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touches the real OS keychain under a separate service name; run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let store = KeyringStore {
            service: "com.sntaks.derivcopytrader.test",
        };

        store.set(Role::Master, "round-trip-token").unwrap();
        assert_eq!(
            store.get(Role::Master).unwrap().as_deref(),
            Some("round-trip-token")
        );
        store.delete(Role::Master).unwrap();
        assert_eq!(store.get(Role::Master).unwrap(), None);
        store.delete(Role::Master).unwrap();
    }

    #[test]
    fn mask_shows_only_the_tail() {
        assert_eq!(mask("abcdefgh1234"), "••••1234");
        assert_eq!(mask("ab"), "••••ab");
    }
}
