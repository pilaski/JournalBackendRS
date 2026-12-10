//! The secret store's behaviour, over keyring-core's in-memory mock store.
//! (The platform stores need a desktop session; see `native_store_round_trip`.)

use std::sync::Arc;

use journal_store::backend::SecretRef;
use journal_store::configuration::SecretStore;
use journal_store::JournalStoreError;
use journal_store_keyring::KeyringSecretStore;
use keyring_core::{mock, Entry, Error};

fn store() -> KeyringSecretStore {
    KeyringSecretStore::with_store(mock::Store::new().unwrap(), "test.journal")
}

#[test]
fn stores_reads_replaces_and_removes_a_secret() {
    let secrets = store();
    let password = SecretRef::new("webdav-password");
    assert_eq!(secrets.secret(&password).unwrap(), None);

    secrets.set_secret(Some("first"), &password).unwrap();
    assert_eq!(secrets.secret(&password).unwrap().as_deref(), Some("first"));
    secrets.set_secret(Some("second"), &password).unwrap();
    assert_eq!(secrets.secret(&password).unwrap().as_deref(), Some("second"));

    secrets.set_secret(None, &password).unwrap();
    assert_eq!(secrets.secret(&password).unwrap(), None);
}

#[test]
fn removing_a_secret_that_is_not_there_is_not_an_error() {
    store().set_secret(None, &SecretRef::new("never-stored")).unwrap();
}

#[test]
fn secrets_are_kept_apart_by_reference() {
    let secrets = store();
    secrets.set_secret(Some("a"), &SecretRef::new("one")).unwrap();
    secrets.set_secret(Some("b"), &SecretRef::new("two")).unwrap();
    assert_eq!(secrets.secret(&SecretRef::new("one")).unwrap().as_deref(), Some("a"));
    assert_eq!(secrets.secret(&SecretRef::new("two")).unwrap().as_deref(), Some("b"));
}

#[test]
fn items_are_named_by_service_and_reference() {
    let backing = mock::Store::new().unwrap();
    let secrets = KeyringSecretStore::with_store(backing.clone(), "test.journal");
    secrets.set_secret(Some("value"), &SecretRef::new("key")).unwrap();

    // Another reader of the same platform store finds the item where the
    // Swift app would have put it: service + account.
    let shared: Arc<keyring_core::CredentialStore> = backing;
    let entry = Entry::new_in_store(&shared, "test.journal", "key").unwrap();
    assert_eq!(entry.get_password().unwrap(), "value");
}

#[test]
fn a_store_failure_becomes_a_storage_failure() {
    let backing = mock::Store::new().unwrap();
    let secrets = KeyringSecretStore::with_store(backing.clone(), "test.journal");
    secrets.set_secret(Some("value"), &SecretRef::new("key")).unwrap();

    // The mock fails the next call on the item that the store will open.
    let shared: Arc<keyring_core::CredentialStore> = backing;
    let entry = Entry::new_in_store(&shared, "test.journal", "key").unwrap();
    let credential: &mock::Cred = entry.as_any().downcast_ref().unwrap();
    credential.set_error(Error::NoStorageAccess("locked".into()));

    let result = secrets.secret(&SecretRef::new("key"));
    assert!(matches!(result, Err(JournalStoreError::StorageFailure(_))), "{result:?}");
}

/// Round trip through the real platform store. Ignored by default: it needs
/// an unlocked keychain or a running Secret Service, and leaves no item behind.
#[cfg(feature = "native")]
#[test]
#[ignore = "needs the platform credential store (run with --ignored on a desktop)"]
fn native_store_round_trip() {
    let secrets = KeyringSecretStore::native("journal-store-keyring.test").unwrap();
    let reference = SecretRef::new("round-trip");
    secrets.set_secret(Some("value"), &reference).unwrap();
    assert_eq!(secrets.secret(&reference).unwrap().as_deref(), Some("value"));
    secrets.set_secret(None, &reference).unwrap();
    assert_eq!(secrets.secret(&reference).unwrap(), None);
}
