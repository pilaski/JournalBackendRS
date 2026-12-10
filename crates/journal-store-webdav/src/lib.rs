//! # journal-store-webdav
//!
//! A journal backend for a folder on a WebDAV server -- Nextcloud,
//! ownCloud, or any other: one Markdown file per day (`2026-09-09.md`),
//! pages beside them, and resources in a subfolder, exactly as the
//! local-folder backend lays them out.
//!
//! The backend keeps a copy of the journal on this device (when given a
//! [`WebDavOptions::local_directory`]), so it opens, reads and takes writes
//! offline. Writes wait in an outbox until the server can be reached;
//! [`SyncingStore::sync`](journal_store::backend::SyncingStore::sync)
//! brings both sides together, and clashes are kept for the user to decide.
//!
//! ```no_run
//! use std::sync::Arc;
//! use journal_store::{BackendDescriptor, BackendRegistry, BackendSettings, CalendarDate, JournalBackend};
//! use journal_store::backend::{SecretRef, SettingValue};
//! use journal_store::configuration::{InMemorySecretStore, SecretStore};
//! use journal_store_webdav::WebDavKind;
//!
//! # async fn demo() -> journal_store::Result<()> {
//! let secrets = Arc::new(InMemorySecretStore::default());
//! let password = SecretRef::new("journal-password");
//! secrets.set_secret(Some("app-password"), &password)?;
//!
//! let mut registry = BackendRegistry::new(secrets);
//! registry.register(WebDavKind::with_local_directory("/var/lib/journal"));
//! let settings = BackendSettings::default()
//!     .with(WebDavKind::URL_KEY, SettingValue::Url("https://cloud.example.com/remote.php/dav/files/me/Journal".parse().unwrap()))
//!     .with(WebDavKind::USERNAME_KEY, SettingValue::Text("me".into()))
//!     .with(WebDavKind::PASSWORD_KEY, SettingValue::Secret(password));
//! let backend = registry.make_backend(&BackendDescriptor::new(WebDavKind::kind_name(), settings))?;
//! backend.open().await?;
//! backend.create(CalendarDate::today(), "# Today\n").await?;
//! if let Some(syncing) = backend.as_syncing_store() {
//!     syncing.sync().await?;
//! }
//! # Ok(()) }
//! ```

#![warn(missing_docs)]

mod attachments;
mod backend;
mod client;
mod foreign_files;
mod journal_settings;
mod kind;
pub mod multistatus;
mod pages;
mod sync;

pub use backend::{WebDavBackend, WebDavOptions};
pub use kind::WebDavKind;
