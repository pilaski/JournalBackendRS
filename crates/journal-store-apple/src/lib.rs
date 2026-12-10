//! Apple platform integration for the journal store.
//!
//! The Swift package reaches four Apple frameworks that have no portable
//! counterpart. This crate brings them to the Rust port, through the `objc2`
//! bindings, behind the hooks the other crates leave for them:
//!
//! | Swift | Here | Hook |
//! |---|---|---|
//! | `SecurityScopedFolder` (security-scoped bookmarks) | `AppleFolderAccess::resolve` | `journal_store_local_folder::FolderAccess` |
//! | `NSFileCoordinator` reads and writes | `AppleFolderAccess` | `FolderAccess` |
//! | `startDownloadingUbiquitousItem` (iCloud placeholders) | `AppleFolderAccess` | `FolderAccess` |
//! | `CoreSpotlightIndex` | `SpotlightEntryIndex` | `journal_store::search::EntryIndex` |
//!
//! The Keychain is covered by `journal-store-keyring`, which uses the same
//! items as the Swift app.
//!
//! ```no_run
//! # #[cfg(target_vendor = "apple")]
//! # fn demo() {
//! use std::sync::Arc;
//! use journal_store::library::LibraryOptions;
//! use journal_store_apple::{AppleFolderAccess, SpotlightEntryIndex};
//! use journal_store_local_folder::LocalFolderKind;
//!
//! let mut registry = journal_store::BackendRegistry::default();
//! registry.register(LocalFolderKind::with_access(Arc::new(AppleFolderAccess)));
//! let options = LibraryOptions { index: Arc::new(SpotlightEntryIndex), ..LibraryOptions::default() };
//! # }
//! ```
//!
//! On other platforms the crate is empty, so it can sit in a cross-platform
//! app's dependencies unconditionally.
//!
//! # Testing
//!
//! Like the Swift package's Spotlight code, this crate cannot be exercised on
//! the Linux machines the rest of the workspace is tested on. It is
//! type-checked for macOS and iOS (`cargo check --target aarch64-apple-darwin`
//! and `--target aarch64-apple-ios`); its behaviour needs a Mac.

#![cfg(target_vendor = "apple")]
#![warn(missing_docs)]

mod folder_access;
mod spotlight;

pub use folder_access::{make_bookmark, AppleFolderAccess};
pub use spotlight::SpotlightEntryIndex;
