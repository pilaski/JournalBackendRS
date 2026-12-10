//! # journal-store-local-folder
//!
//! A journal backend for a folder on this device: one Markdown file per day
//! (`2026-09-09.md`), pages beside them, and resources in a subfolder. The
//! folder may be synced by anything -- iCloud Drive, Dropbox, Syncthing --
//! which is why every write quotes the revision it expects to replace, and
//! why the folder is watched for changes made elsewhere.
//!
//! ```no_run
//! use std::sync::Arc;
//! use journal_store::{BackendRegistry, BackendDescriptor, BackendSettings, CalendarDate, JournalBackend};
//! use journal_store::backend::{FolderReference, SettingValue};
//! use journal_store_local_folder::LocalFolderKind;
//!
//! # async fn demo() -> journal_store::Result<()> {
//! let mut registry = BackendRegistry::default();
//! registry.register(LocalFolderKind::default());
//! let settings = BackendSettings::default()
//!     .with(LocalFolderKind::FOLDER_KEY, SettingValue::Folder(FolderReference::from_path("/tmp/journal")?));
//! let backend = registry.make_backend(&BackendDescriptor::new(LocalFolderKind::kind_name(), settings))?;
//! backend.open().await?;
//! backend.create(CalendarDate::today(), "# Today\n").await?;
//! # Ok(()) }
//! ```

#![warn(missing_docs)]

mod access;
mod attachments;
mod backend;
mod coordination;
mod foreign_files;
mod journal_settings;
mod kind;
mod pages;
mod watching;

pub use access::{FileOperation, FolderAccess, PlainFolderAccess, ResolvedFolder};
pub use backend::LocalFolderBackend;
pub use kind::LocalFolderKind;
