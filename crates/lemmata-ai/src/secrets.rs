//! OS keychain API key storage with session-memory fallback and optional env-var lookup.
//! Mirrors `crates/lemmata-shell/src/overleaf.rs`.

use std::collections::HashMap;
use std::sync::Mutex;

pub const KEYRING_SERVICE: &str = "lemmata-ai";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretStorage {
    Keyring,
    SessionMemory,
    EnvVar,
}

#[derive(Default)]
pub struct SecretStore {
    memory: Mutex<HashMap<String, String>>,
}

impl SecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self, profile_id: &str, key: &str) -> Result<SecretStorage, String> {
        let trimmed = key.trim();
        if trimmed.is_empty() {
            self.delete(profile_id);
            return Ok(SecretStorage::SessionMemory);
        }
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, profile_id)
            && entry.set_password(trimmed).is_ok()
        {
            if let Ok(mut mem) = self.memory.lock() {
                mem.remove(profile_id);
            }
            return Ok(SecretStorage::Keyring);
        }
        if let Ok(mut mem) = self.memory.lock() {
            mem.insert(profile_id.to_owned(), trimmed.to_owned());
        }
        Ok(SecretStorage::SessionMemory)
    }

    pub fn get(&self, profile_id: &str, env_var: Option<&str>) -> Option<(String, SecretStorage)> {
        if let Ok(mem) = self.memory.lock()
            && let Some(val) = mem.get(profile_id)
            && !val.is_empty()
        {
            return Some((val.clone(), SecretStorage::SessionMemory));
        }
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, profile_id)
            && let Ok(val) = entry.get_password()
            && !val.is_empty()
        {
            return Some((val, SecretStorage::Keyring));
        }
        if let Some(var) = env_var
            && let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            return Some((val.trim().to_owned(), SecretStorage::EnvVar));
        }
        None
    }

    pub fn status(&self, profile_id: &str, env_var: Option<&str>) -> Option<SecretStorage> {
        self.get(profile_id, env_var).map(|(_, s)| s)
    }

    pub fn delete(&self, profile_id: &str) {
        if let Ok(mut mem) = self.memory.lock() {
            mem.remove(profile_id);
        }
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, profile_id) {
            let _ = entry.delete_credential();
        }
    }
}
