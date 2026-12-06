//! OS Keychain secret storage (service `"com.comfyview.app"`).
//!
//! Stores secrets exclusively: `mobile_server_password`, `nas_feed_token`, and
//! `mobile_session_secret`. Non-secret configuration lives in `settings.json`.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

pub const KEYRING_SERVICE: &str = "com.comfyview.app";
pub const ENTRY_MOBILE_PASSWORD: &str = "mobile_server_password";
pub const ENTRY_NAS_TOKEN: &str = "nas_feed_token";
pub const ENTRY_NAS_LEGACY_JSON: &str = "nas_feed";
pub const ENTRY_MOBILE_SESSION_SECRET: &str = "mobile_session_secret";

/// Abstraction over OS keychain backends so tests run in-memory without touching system credentials.
pub trait KeyringBackend: Send + Sync {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, String>;
    fn set(&self, service: &str, user: &str, value: &str) -> Result<(), String>;
    fn delete(&self, service: &str, user: &str) -> Result<(), String>;
}

/// Real OS credential store backed by `keyring`.
#[derive(Debug, Default)]
pub struct OsKeyringBackend;

impl KeyringBackend for OsKeyringBackend {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, String> {
        let entry = keyring::Entry::new(service, user).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, service: &str, user: &str, value: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, user).map_err(|e| e.to_string())?;
        entry.set_password(value).map_err(|e| e.to_string())
    }

    fn delete(&self, service: &str, user: &str) -> Result<(), String> {
        let entry = keyring::Entry::new(service, user).map_err(|e| e.to_string())?;
        match entry.delete_password() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// In-memory keychain backend for unit and integration tests.
#[derive(Debug, Default)]
pub struct MemoryKeyringBackend {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl MemoryKeyringBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl KeyringBackend for MemoryKeyringBackend {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, String> {
        let map = self.entries.lock().unwrap();
        Ok(map.get(&(service.to_string(), user.to_string())).cloned())
    }

    fn set(&self, service: &str, user: &str, value: &str) -> Result<(), String> {
        let mut map = self.entries.lock().unwrap();
        map.insert((service.to_string(), user.to_string()), value.to_string());
        Ok(())
    }

    fn delete(&self, service: &str, user: &str) -> Result<(), String> {
        let mut map = self.entries.lock().unwrap();
        map.remove(&(service.to_string(), user.to_string()));
        Ok(())
    }
}

/// Legacy `"nas_feed"` JSON shape previously stored in OS Keychain.
/// Kept read-only for 1-time migration into `settings.json` + `nas_feed_token`.
#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct LegacyNasConfig {
    pub url: String,
    pub token: String,
    pub local_root: String,
    pub remote_root: String,
}

/// Store for ComfyView secrets in OS Keychain.
#[derive(Clone)]
pub struct SecretStore {
    backend: Arc<dyn KeyringBackend>,
}

impl SecretStore {
    pub fn os() -> Self {
        Self {
            backend: Arc::new(OsKeyringBackend),
        }
    }

    pub fn with_backend(backend: Arc<dyn KeyringBackend>) -> Self {
        Self { backend }
    }

    pub fn get_secret(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self
            .backend
            .get(KEYRING_SERVICE, key)?
            .filter(|v| !v.is_empty()))
    }

    pub fn set_secret(&self, key: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            self.backend.delete(KEYRING_SERVICE, key)
        } else {
            self.backend.set(KEYRING_SERVICE, key, value)
        }
    }

    pub fn delete_secret(&self, key: &str) -> Result<(), String> {
        self.backend.delete(KEYRING_SERVICE, key)
    }

    pub fn has_secret(&self, key: &str) -> Result<bool, String> {
        Ok(self.get_secret(key)?.is_some())
    }

    pub fn get_mobile_password(&self) -> Result<Option<String>, String> {
        self.get_secret(ENTRY_MOBILE_PASSWORD)
    }

    pub fn set_mobile_password(&self, password: &str) -> Result<(), String> {
        self.set_secret(ENTRY_MOBILE_PASSWORD, password)
    }

    pub fn get_mobile_session_secret(&self) -> Result<Option<String>, String> {
        self.get_secret(ENTRY_MOBILE_SESSION_SECRET)
    }

    pub fn set_mobile_session_secret(&self, secret: &str) -> Result<(), String> {
        self.set_secret(ENTRY_MOBILE_SESSION_SECRET, secret)
    }

    /// Read the NAS token from `nas_feed_token`, falling back read-only to legacy `nas_feed` JSON.
    pub fn get_nas_token(&self) -> Result<Option<String>, String> {
        if let Some(tok) = self.get_secret(ENTRY_NAS_TOKEN)? {
            return Ok(Some(tok));
        }
        if let Some(legacy) = self.read_legacy_nas_config()? {
            if !legacy.token.is_empty() {
                return Ok(Some(legacy.token));
            }
        }
        Ok(None)
    }

    /// Store only the NAS token in OS Keychain (`nas_feed_token`). Empty deletes both
    /// `nas_feed_token` and any leftover legacy `nas_feed` entry so the cleared token cannot resurrect.
    pub fn set_nas_token(&self, token: &str) -> Result<(), String> {
        self.set_secret(ENTRY_NAS_TOKEN, token)?;
        if token.is_empty() {
            self.delete_secret(ENTRY_NAS_LEGACY_JSON)?;
        }
        Ok(())
    }

    /// Read-only helper for migrating the legacy `"nas_feed"` JSON entry.
    pub fn read_legacy_nas_config(&self) -> Result<Option<LegacyNasConfig>, String> {
        let Some(raw) = self.backend.get(KEYRING_SERVICE, ENTRY_NAS_LEGACY_JSON)? else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str::<LegacyNasConfig>(&raw)
            .map(Some)
            .map_err(|e| format!("Invalid legacy nas_feed JSON: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_delete_and_empty_string_removes_secret() {
        let store = SecretStore::with_backend(Arc::new(MemoryKeyringBackend::new()));
        assert!(!store.has_secret(ENTRY_MOBILE_PASSWORD).unwrap());
        assert_eq!(store.get_mobile_password().unwrap(), None);

        store.set_mobile_password("hunter2").unwrap();
        assert!(store.has_secret(ENTRY_MOBILE_PASSWORD).unwrap());
        assert_eq!(
            store.get_mobile_password().unwrap().as_deref(),
            Some("hunter2")
        );

        // Empty string deletes the secret
        store.set_mobile_password("").unwrap();
        assert!(!store.has_secret(ENTRY_MOBILE_PASSWORD).unwrap());
        assert_eq!(store.get_mobile_password().unwrap(), None);

        store.set_mobile_session_secret("sess-abc").unwrap();
        assert_eq!(
            store.get_mobile_session_secret().unwrap().as_deref(),
            Some("sess-abc")
        );
        store.delete_secret(ENTRY_MOBILE_SESSION_SECRET).unwrap();
        assert_eq!(store.get_mobile_session_secret().unwrap(), None);
    }

    #[test]
    fn nas_token_falls_back_to_legacy_json_read_only() {
        let backend = Arc::new(MemoryKeyringBackend::new());
        backend
            .set(
                KEYRING_SERVICE,
                ENTRY_NAS_LEGACY_JSON,
                r#"{"url":"http://nas:4882","token":"legacy-tok","localRoot":"Z:/img","remoteRoot":"/img"}"#,
            )
            .unwrap();

        let store = SecretStore::with_backend(backend.clone());
        assert_eq!(
            store.get_nas_token().unwrap().as_deref(),
            Some("legacy-tok")
        );

        let legacy = store.read_legacy_nas_config().unwrap().unwrap();
        assert_eq!(legacy.url, "http://nas:4882");
        assert_eq!(legacy.local_root, "Z:/img");
        assert_eq!(legacy.remote_root, "/img");

        // Writing a new nas_feed_token overrides fallback without touching legacy JSON
        store.set_nas_token("new-tok").unwrap();
        assert_eq!(store.get_nas_token().unwrap().as_deref(), Some("new-tok"));
        assert!(backend
            .get(KEYRING_SERVICE, ENTRY_NAS_LEGACY_JSON)
            .unwrap()
            .is_some());
    }

    #[test]
    fn clearing_nas_token_deletes_legacy_json_and_prevents_resurrection() {
        let backend = Arc::new(MemoryKeyringBackend::new());
        backend
            .set(
                KEYRING_SERVICE,
                ENTRY_NAS_LEGACY_JSON,
                r#"{"url":"http://nas:4882","token":"legacy-tok","localRoot":"Z:/img","remoteRoot":"/img"}"#,
            )
            .unwrap();
        backend
            .set(KEYRING_SERVICE, ENTRY_NAS_TOKEN, "legacy-tok")
            .unwrap();

        let store = SecretStore::with_backend(backend.clone());
        store.set_nas_token("").unwrap();

        assert_eq!(store.get_nas_token().unwrap(), None);
        assert_eq!(backend.get(KEYRING_SERVICE, ENTRY_NAS_TOKEN).unwrap(), None);
        assert_eq!(
            backend.get(KEYRING_SERVICE, ENTRY_NAS_LEGACY_JSON).unwrap(),
            None
        );
    }
}
