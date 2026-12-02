//! Credentials live in the operating system's keychain (Windows Credential Manager, macOS
//! Keychain, Secret Service on Linux). They are never written to the config file or the logs.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context as _, Result};

use crate::backend::Secret;

pub const SERVICE: &str = "undertow";

pub trait SecretStore: Send + Sync {
    fn get(&self, server_id: &str) -> Result<Option<Secret>>;
    fn set(&self, server_id: &str, secret: &Secret) -> Result<()>;
    fn delete(&self, server_id: &str) -> Result<()>;
}

/// The OS keychain, through the `keyring` crate.
#[derive(Default)]
pub struct Keychain;

impl Keychain {
    fn entry(&self, server_id: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(SERVICE, server_id).context("open the system keychain")
    }
}

impl SecretStore for Keychain {
    fn get(&self, server_id: &str) -> Result<Option<Secret>> {
        match self.entry(server_id)?.get_password() {
            Ok(text) => Ok(Some(
                serde_json::from_str(&text).context("the stored credential is unreadable")?,
            )),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("read the system keychain: {e}")),
        }
    }

    fn set(&self, server_id: &str, secret: &Secret) -> Result<()> {
        let text = serde_json::to_string(secret)?;
        self.entry(server_id)?
            .set_password(&text)
            .map_err(|e| anyhow::anyhow!("write the system keychain: {e}"))
    }

    fn delete(&self, server_id: &str) -> Result<()> {
        match self.entry(server_id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow::anyhow!("delete from the system keychain: {e}")),
        }
    }
}

/// In-memory store for tests and for `--demo` style runs. Nothing touches the disk.
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<HashMap<String, Secret>>,
}

impl SecretStore for MemoryStore {
    fn get(&self, server_id: &str) -> Result<Option<Secret>> {
        Ok(self.map.lock().unwrap().get(server_id).cloned())
    }

    fn set(&self, server_id: &str, secret: &Secret) -> Result<()> {
        self.map
            .lock()
            .unwrap()
            .insert(server_id.to_string(), secret.clone());
        Ok(())
    }

    fn delete(&self, server_id: &str) -> Result<()> {
        self.map.lock().unwrap().remove(server_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let s = MemoryStore::default();
        assert!(s.get("a").unwrap().is_none());
        let secret = Secret::Password {
            password: "pw".into(),
        };
        s.set("a", &secret).unwrap();
        assert_eq!(s.get("a").unwrap(), Some(secret));
        s.delete("a").unwrap();
        assert!(s.get("a").unwrap().is_none());
        s.delete("a").unwrap();
    }

    #[test]
    fn secrets_serialise_as_tagged_json() {
        let j = serde_json::to_string(&Secret::Token {
            token: "t".into(),
            user_id: "u".into(),
        })
        .unwrap();
        assert!(j.contains("\"type\":\"token\""));
        let back: Secret = serde_json::from_str(&j).unwrap();
        assert!(matches!(back, Secret::Token { .. }));
    }
}
