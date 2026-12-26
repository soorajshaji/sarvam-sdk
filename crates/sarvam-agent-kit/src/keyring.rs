//! API key storage in the OS keychain (Windows Credential Manager, macOS
//! Keychain, Linux Secret Service), behind a trait so tests use a fake.

use std::sync::Mutex;

use serde::Serialize;

/// Keychain service of the Sarvam API key, shared by every app on this SDK.
pub const SERVICE: &str = "sarvam";
pub const USER: &str = "api-key";
/// Where versions before 0.1.0 of this SDK kept the key. Read once and copied to [`SERVICE`].
pub const LEGACY_SERVICE: &str = "sarvam-desktop";

#[derive(Debug, thiserror::Error)]
#[error("keychain error: {0}")]
pub struct SecretError(pub String);

pub trait SecretStore: Send + Sync {
    fn get(&self) -> Result<Option<String>, SecretError>;
    fn set(&self, value: &str) -> Result<(), SecretError>;
    /// Deleting a missing entry is not an error.
    fn delete(&self) -> Result<(), SecretError>;
}

/// The real OS keychain.
pub struct KeyringStore {
    service: String,
    user: String,
    /// An older entry to copy from when this one is empty.
    legacy: Option<(String, String)>,
}

impl Default for KeyringStore {
    /// The Sarvam API key. A key saved under [`LEGACY_SERVICE`] is copied here on first read;
    /// the old entry is left in place so older app versions keep working.
    fn default() -> Self {
        KeyringStore { service: SERVICE.into(), user: USER.into(), legacy: Some((LEGACY_SERVICE.into(), USER.into())) }
    }
}

impl KeyringStore {
    /// Any keychain entry, e.g. a per-agent MCP token.
    pub fn named(service: &str, user: &str) -> Self {
        KeyringStore { service: service.into(), user: user.into(), legacy: None }
    }

    fn entry(&self) -> Result<::keyring::Entry, SecretError> {
        ::keyring::Entry::new(&self.service, &self.user).map_err(|e| SecretError(e.to_string()))
    }
}

impl SecretStore for KeyringStore {
    fn get(&self) -> Result<Option<String>, SecretError> {
        let found = match self.entry()?.get_password() {
            Ok(v) => return Ok(Some(v)),
            Err(::keyring::Error::NoEntry) => None,
            Err(e) => return Err(SecretError(e.to_string())),
        };
        let Some((service, user)) = &self.legacy else { return Ok(found) };
        let old = KeyringStore::named(service, user).get()?;
        if let Some(v) = &old {
            // Best effort: if the copy fails, the old entry is still read next time.
            let _ = self.set(v);
        }
        Ok(old)
    }

    fn set(&self, value: &str) -> Result<(), SecretError> {
        self.entry()?.set_password(value).map_err(|e| SecretError(e.to_string()))
    }

    fn delete(&self) -> Result<(), SecretError> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(::keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError(e.to_string())),
        }
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<String>>);

impl MemoryStore {
    pub fn with(value: &str) -> Self {
        MemoryStore(Mutex::new(Some(value.into())))
    }
}

impl SecretStore for MemoryStore {
    fn get(&self) -> Result<Option<String>, SecretError> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn set(&self, value: &str) -> Result<(), SecretError> {
        *self.0.lock().unwrap() = Some(value.into());
        Ok(())
    }
    fn delete(&self) -> Result<(), SecretError> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

/// Where the active key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum KeySource {
    Keychain,
    Env,
    None,
}

/// Startup order: keychain, then `SARVAM_API_KEY`, then nothing. A keychain
/// read error falls through to the env var.
pub fn resolve_key(store: &dyn SecretStore, env_key: Option<String>) -> (Option<String>, KeySource) {
    let clean = |k: String| Some(k.trim().to_string()).filter(|k| !k.is_empty());
    if let Ok(Some(k)) = store.get() {
        if let Some(k) = clean(k) {
            return (Some(k), KeySource::Keychain);
        }
    }
    match env_key.and_then(clean) {
        Some(k) => (Some(k), KeySource::Env),
        None => (None, KeySource::None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Broken;
    impl SecretStore for Broken {
        fn get(&self) -> Result<Option<String>, SecretError> {
            Err(SecretError("locked".into()))
        }
        fn set(&self, _: &str) -> Result<(), SecretError> {
            Err(SecretError("locked".into()))
        }
        fn delete(&self) -> Result<(), SecretError> {
            Err(SecretError("locked".into()))
        }
    }

    #[test]
    fn fallback_order() {
        assert_eq!(resolve_key(&MemoryStore::with("kc"), Some("env".into())), (Some("kc".into()), KeySource::Keychain));
        assert_eq!(resolve_key(&MemoryStore::default(), Some(" env ".into())), (Some("env".into()), KeySource::Env));
        assert_eq!(resolve_key(&MemoryStore::default(), Some("  ".into())), (None, KeySource::None));
        assert_eq!(resolve_key(&MemoryStore::default(), None), (None, KeySource::None));
        assert_eq!(resolve_key(&MemoryStore::with("   "), Some("env".into())), (Some("env".into()), KeySource::Env));
        assert_eq!(resolve_key(&Broken, Some("env".into())), (Some("env".into()), KeySource::Env));
    }

    #[test]
    fn memory_store_roundtrip() {
        let s = MemoryStore::default();
        s.set("abc").unwrap();
        assert_eq!(s.get().unwrap().as_deref(), Some("abc"));
        s.delete().unwrap();
        s.delete().unwrap();
        assert_eq!(s.get().unwrap(), None);
    }

    /// Writes to the real OS keychain under test-only service names.
    /// Run with `cargo test -p sarvam-agent-kit -- --ignored keychain`.
    #[test]
    #[ignore]
    fn real_keychain_roundtrip() {
        let s = KeyringStore::named("sarvam-sdk-test", "api-key");
        s.set("test-value").unwrap();
        assert_eq!(s.get().unwrap().as_deref(), Some("test-value"));
        s.delete().unwrap();
        assert_eq!(s.get().unwrap(), None);
    }

    /// A key under the old service is copied to the new one and left in place.
    #[test]
    #[ignore]
    fn real_keychain_migrates_the_legacy_entry() {
        let old = KeyringStore::named("sarvam-sdk-test-old", "api-key");
        let new = KeyringStore { service: "sarvam-sdk-test-new".into(), user: "api-key".into(), legacy: Some(("sarvam-sdk-test-old".into(), "api-key".into())) };
        new.delete().unwrap();
        old.set("legacy-value").unwrap();
        assert_eq!(new.get().unwrap().as_deref(), Some("legacy-value"));
        assert_eq!(KeyringStore::named("sarvam-sdk-test-new", "api-key").get().unwrap().as_deref(), Some("legacy-value"), "copied");
        assert_eq!(old.get().unwrap().as_deref(), Some("legacy-value"), "old entry kept");
        old.delete().unwrap();
        new.delete().unwrap();
    }
}
