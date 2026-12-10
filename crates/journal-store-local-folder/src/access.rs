//! How the backend gets at the folder: a hook for platform file access.
//!
//! On most systems a folder is a path, and reading a file is reading it. On
//! Apple platforms the Swift version does three things more, all through
//! Foundation:
//!
//! - it resolves the folder's *security-scoped bookmark* and holds the
//!   access it grants while the journal is open (a sandboxed app may only
//!   touch a folder the user chose through such a bookmark);
//! - it reads and writes through `NSFileCoordinator`, so iCloud Drive and
//!   File Provider extensions never see a half-written file;
//! - it asks iCloud to download a file that is only a placeholder.
//!
//! This crate stays platform-neutral by asking a [`FolderAccess`] for each
//! of these. The default, [`PlainFolderAccess`], uses paths as they are; the
//! `journal-store-apple` crate implements the trait over Foundation.

use std::any::Any;
use std::path::{Path, PathBuf};

use journal_store::backend::FolderReference;
use journal_store::{JournalStoreError, Result};

/// A folder resolved for use, and whatever keeps it usable.
pub struct ResolvedFolder {
    /// The journal's own folder.
    pub path: PathBuf,
    /// The reference to save in place of the one given, when it changed (a
    /// stale bookmark re-minted, say).
    pub refreshed: Option<FolderReference>,
    /// Held while the journal is open and dropped when it closes: on Apple
    /// platforms, the security-scoped access to the folder.
    pub access: Option<Box<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedFolder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedFolder")
            .field("path", &self.path)
            .field("refreshed", &self.refreshed)
            .field("holds_access", &self.access.is_some())
            .finish()
    }
}

/// A file operation run under [`FolderAccess`] coordination. It is given the
/// path to use (a coordinator may hand out a different one).
pub type FileOperation<'a> = &'a mut dyn FnMut(&Path) -> Result<()>;

/// The platform's way of getting at a folder and its files.
///
/// Every method has a plain default, so an implementation overrides only
/// what its platform needs. Methods are synchronous, as the file operations
/// they wrap are (journal files are small and local).
pub trait FolderAccess: Send + Sync {
    /// Resolves `reference` to the journal's folder, starting any access the
    /// platform requires. The default uses the reference's path.
    fn resolve(&self, reference: &FolderReference) -> Result<ResolvedFolder> {
        let path = reference.resolved_path().ok_or_else(|| JournalStoreError::LocationUnavailable {
            reason: "It is not a folder on this device. Choose it again in Settings.".to_owned(),
        })?;
        Ok(ResolvedFolder { path, refreshed: None, access: None })
    }

    /// Asks whatever syncs the folder to download `path`, which is only a
    /// placeholder now. The default does nothing: the backend waits a while
    /// for the platform's sync client to download it on its own.
    fn request_download(&self, _path: &Path) {}

    /// Runs `read` on `path` so no other process writes it meanwhile.
    fn coordinate_reading(&self, path: &Path, read: FileOperation<'_>) -> Result<()> {
        read(path)
    }

    /// Runs `write` on `path` so no other process reads or writes it
    /// meanwhile. `deleting` says the write removes the file (rather than
    /// replacing its content).
    fn coordinate_writing(&self, path: &Path, _deleting: bool, write: FileOperation<'_>) -> Result<()> {
        write(path)
    }
}

/// Paths used as they are, with no coordination: right everywhere but in an
/// Apple sandbox or an iCloud Drive folder.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlainFolderAccess;

impl FolderAccess for PlainFolderAccess {}
