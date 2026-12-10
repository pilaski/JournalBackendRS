//! Keeps the journal backends' credentials in the platform's credential store.
//!
//! The core crate names a credential by [`SecretRef`] in its settings and asks
//! a [`SecretStore`] for the value. It ships only an in-memory store, so that
//! the core does not pull in a platform API. This crate is the Rust
//! counterpart of the Swift package's `KeychainSecretStore`: it keeps each
//! secret as one item in the platform's own store, through the
//! [`keyring-core`](keyring_core) ecosystem.
//!
//! | Platform | Store | Crate |
//! |---|---|---|
//! | macOS | the login keychain (as the Swift app) | `apple-native-keyring-store` (`keychain`) |
//! | iOS | the data-protection keychain | `apple-native-keyring-store` (`protected`) |
//! | Windows | Credential Manager | `windows-native-keyring-store` |
//! | Linux, BSD | Secret Service (GNOME Keyring, KWallet) | `zbus-secret-service-keyring-store` |
//!
//! Each secret is one item: *service* is the app's service name (one per app,
//! as in Swift), *user* (the keychain's account) is the [`SecretRef`]'s key.
//! An app that used the Swift package on macOS and passes the same service
//! name finds the passwords it stored there.
//!
//! ```no_run
//! use std::sync::Arc;
//! use journal_store::backend::BackendRegistry;
//! use journal_store_keyring::KeyringSecretStore;
//!
//! let secrets = KeyringSecretStore::native("com.example.Journal.backend")?;
//! let registry = BackendRegistry::new(Arc::new(secrets));
//! # Ok::<(), journal_store::JournalStoreError>(())
//! ```
//!
//! # Features
//!
//! - `native` (default): the platform stores above, and
//!   [`KeyringSecretStore::native`]. Without it, the crate builds everywhere
//!   and the app hands in a store of its own with
//!   [`KeyringSecretStore::with_store`].
//!
//! # Differences from the Swift store
//!
//! - The Swift store sets `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`
//!   on new items. The legacy macOS keychain has no such attribute; on iOS
//!   the protected store's own default applies ("after first unlock"), and
//!   items are not synced to iCloud unless configured.
//! - Calls block on the platform store (on Linux a D-Bus round trip). They are
//!   short and rare (once per backend open), so the trait stays synchronous,
//!   as in Swift.

use std::sync::Arc;

use journal_store::backend::{Result, SecretRef};
use journal_store::configuration::SecretStore;
use journal_store::JournalStoreError;
use keyring_core::{CredentialStore, Entry, Error};

/// A [`SecretStore`] over a `keyring-core` credential store.
pub struct KeyringSecretStore {
    store: Arc<CredentialStore>,
    service: String,
}

impl std::fmt::Debug for KeyringSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyringSecretStore")
            .field("store", &self.store.vendor())
            .field("service", &self.service)
            .finish()
    }
}

impl KeyringSecretStore {
    /// A store over a credential store the caller chose: another platform
    /// store, a configured one (an iOS access group, say), or
    /// `keyring_core::mock::Store` in tests.
    pub fn with_store(store: Arc<CredentialStore>, service: impl Into<String>) -> Self {
        Self { store, service: service.into() }
    }

    /// A store over the platform's own credential store (see the table in the
    /// crate docs). `service` names the app's items, one per app, e.g.
    /// `"com.example.Journal.backend"`.
    ///
    /// Fails with [`JournalStoreError::Unsupported`] on a platform without a
    /// store this crate knows, and with [`JournalStoreError::StorageFailure`]
    /// when the store cannot be opened (on Linux: no Secret Service running).
    #[cfg(feature = "native")]
    pub fn native(service: impl Into<String>) -> Result<Self> {
        Ok(Self::with_store(native_store()?, service))
    }

    /// The service name the items are stored under.
    pub fn service(&self) -> &str {
        &self.service
    }

    fn entry(&self, reference: &SecretRef) -> Result<Entry> {
        Entry::new_in_store(&self.store, &self.service, &reference.key).map_err(|error| failure("find", error))
    }
}

impl SecretStore for KeyringSecretStore {
    fn secret(&self, reference: &SecretRef) -> Result<Option<String>> {
        match self.entry(reference)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(failure("read", error)),
        }
    }

    fn set_secret(&self, secret: Option<&str>, reference: &SecretRef) -> Result<()> {
        let entry = self.entry(reference)?;
        match secret {
            // `set_password` updates an item in place where it exists.
            Some(secret) => entry.set_password(secret).map_err(|error| failure("store", error)),
            None => match entry.delete_credential() {
                Ok(()) | Err(Error::NoEntry) => Ok(()),
                Err(error) => Err(failure("delete", error)),
            },
        }
    }
}

/// A platform error as the core's error, worded like the Swift store's.
fn failure(action: &str, error: Error) -> JournalStoreError {
    JournalStoreError::StorageFailure(format!("The credential store refused to {action} this credential ({error})."))
}

/// The platform's own store.
#[cfg(feature = "native")]
fn native_store() -> Result<Arc<CredentialStore>> {
    #[allow(unused_mut, unused_assignments)]
    let mut store: Option<keyring_core::Result<Arc<CredentialStore>>> = None;

    #[cfg(target_os = "macos")]
    {
        store = Some(apple_native_keyring_store::keychain::Store::new().map(|s| s as Arc<CredentialStore>));
    }
    #[cfg(target_os = "ios")]
    {
        store = Some(apple_native_keyring_store::protected::Store::new().map(|s| s as Arc<CredentialStore>));
    }
    #[cfg(target_os = "windows")]
    {
        store = Some(windows_native_keyring_store::Store::new().map(|s| s as Arc<CredentialStore>));
    }
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    {
        store = Some(zbus_secret_service_keyring_store::Store::new().map(|s| s as Arc<CredentialStore>));
    }

    match store {
        Some(Ok(store)) => Ok(store),
        Some(Err(error)) => Err(JournalStoreError::StorageFailure(format!(
            "The platform's credential store cannot be opened ({error})."
        ))),
        None => Err(JournalStoreError::Unsupported("a credential store on this platform".to_owned())),
    }
}
