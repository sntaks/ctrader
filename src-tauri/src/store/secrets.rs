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

pub struct KeyringStore;

impl KeyringStore {
    fn entry(role: Role) -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, role.as_str())
            .map_err(|e| format!("OS keychain unavailable: {e}"))
    }
}

impl TokenStore for KeyringStore {
    fn get(&self, role: Role) -> Result<Option<String>, String> {
        match Self::entry(role)?.get_password() {
            Ok(token) => Ok(Some(token)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(format!(
                "Could not read the token from the OS keychain: {e}"
            )),
        }
    }

    fn set(&self, role: Role, token: &str) -> Result<(), String> {
        Self::entry(role)?
            .set_password(token)
            .map_err(|e| format!("Could not save the token to the OS keychain: {e}"))
    }

    fn delete(&self, role: Role) -> Result<(), String> {
        match Self::entry(role)?.delete_credential() {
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

    #[test]
    fn mask_shows_only_the_tail() {
        assert_eq!(mask("abcdefgh1234"), "••••1234");
        assert_eq!(mask("ab"), "••••ab");
    }
}
