//! Where credentials are kept.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::backend::{Result, SecretRef};

/// Keeps credentials out of settings files.
///
/// Settings name a secret by [`SecretRef`]; the value lives here. The Swift
/// app uses the Apple keychain. This crate ships only an in-memory store, so
/// that the core needs no platform API: the `journal-store-keyring` crate
/// implements this trait over the platform's credential store (macOS and iOS
/// Keychain, Windows Credential Manager, the Secret Service on Linux), and an
/// app can implement it over anything else.
pub trait SecretStore: Send + Sync {
    /// The secret for `reference`, if one is stored.
    fn secret(&self, reference: &SecretRef) -> Result<Option<String>>;
    /// Stores (or, with `None`, removes) the secret for `reference`.
    fn set_secret(&self, secret: Option<&str>, reference: &SecretRef) -> Result<()>;
}

/// Secrets in memory, for tests and for apps that ask every launch.
#[derive(Debug, Default)]
pub struct InMemorySecretStore {
    secrets: Mutex<HashMap<String, String>>,
}

impl SecretStore for InMemorySecretStore {
    fn secret(&self, reference: &SecretRef) -> Result<Option<String>> {
        Ok(self.secrets.lock().expect("secret store lock").get(&reference.key).cloned())
    }

    fn set_secret(&self, secret: Option<&str>, reference: &SecretRef) -> Result<()> {
        let mut secrets = self.secrets.lock().expect("secret store lock");
        match secret {
            Some(value) => {
                secrets.insert(reference.key.clone(), value.to_owned());
            }
            None => {
                secrets.remove(&reference.key);
            }
        }
        Ok(())
    }
}
