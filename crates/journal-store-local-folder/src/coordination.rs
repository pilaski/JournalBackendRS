//! Reading and writing files that a sync service may be holding.
//!
//! iCloud Drive keeps a file that has not been downloaded as a hidden
//! placeholder, `.2026-09-09.md.icloud`. A listing shows the placeholder, a
//! read must wait for the download, and a create must not make a second file
//! for a day that is only not here *yet*. (On Apple platforms the Swift
//! version also asks iCloud to start the download and goes through
//! `NSFileCoordinator`; neither exists here, so a read waits for whatever
//! downloads the file -- typically the iCloud client -- and gives up after
//! [`DOWNLOAD_WAIT`].)

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use journal_store::{EntryMetadata, EntryRevision, JournalStoreError, Result};

use crate::backend::Inner;
use crate::LocalFolderBackend;

/// How long a read waits for a placeholder to be downloaded.
pub const DOWNLOAD_WAIT: Duration = Duration::from_secs(10);

/// The placeholder iCloud keeps for `path` while it is not downloaded.
pub fn placeholder_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    path.with_file_name(format!(".{name}.icloud"))
}

/// The real name behind a placeholder name, or `None` for any other name.
pub fn name_behind_placeholder(name: &str) -> Option<String> {
    let inner = name.strip_prefix('.')?.strip_suffix(".icloud")?;
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// Whether `path` is only a placeholder right now.
pub fn is_placeholder(path: &Path) -> bool {
    !path.exists() && placeholder_path(path).exists()
}

/// Whether `path` exists, or is on its way.
pub fn exists_or_is_coming(path: &Path) -> bool {
    path.exists() || is_placeholder(path)
}

impl LocalFolderBackend {
    /// The bytes of `path`, waiting a while for a placeholder to download;
    /// `None` if there is no such file at all.
    pub(crate) async fn read_document(&self, path: &Path) -> Result<Option<Vec<u8>>> {
        if !exists_or_is_coming(path) {
            return Ok(None);
        }
        if is_placeholder(path) {
            let deadline = Instant::now() + DOWNLOAD_WAIT;
            while is_placeholder(path) && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        match fs::read(path) {
            Ok(data) => Ok(Some(data)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(JournalStoreError::storage(format!(
                "{} is in iCloud and has not been downloaded to this device yet.",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))),
            Err(error) => Err(JournalStoreError::storage(error.to_string())),
        }
    }

    /// Replaces `path`'s content, if its revision is still `expecting`.
    pub(crate) fn write_document(&self, data: &[u8], path: &Path, expecting: Option<&EntryRevision>) -> Result<EntryMetadata> {
        if let Some(expected) = expecting {
            let current = if is_placeholder(path) { None } else { Inner::metadata_at(path).revision };
            if current.as_ref() != Some(expected) {
                return Err(JournalStoreError::Conflict { expected: Some(expected.clone()), actual: current });
            }
        }
        Inner::write_atomically(data, path)?;
        self.note_own_change(path);
        Ok(Inner::metadata_at(path))
    }

    /// Creates `path`, failing with `exists()` if it exists or is coming.
    pub(crate) fn create_document(&self, data: &[u8], path: &Path, exists: impl FnOnce() -> JournalStoreError) -> Result<()> {
        if exists_or_is_coming(path) {
            return Err(exists());
        }
        Inner::write_atomically(data, path)?;
        self.note_own_change(path);
        Ok(())
    }

    /// Deletes `path` and any placeholder for it.
    pub(crate) fn delete_document(&self, path: &Path) -> Result<()> {
        for target in [path.to_path_buf(), placeholder_path(path)] {
            if target.exists() {
                fs::remove_file(&target).map_err(|e| JournalStoreError::storage(e.to_string()))?;
            }
        }
        self.note_own_change(path);
        Ok(())
    }

    /// Reads, changes and writes back a small file; `change` returning `None`
    /// removes it. Nothing is written when nothing changed.
    pub(crate) async fn write_file(
        &self,
        path: &Path,
        change: impl FnOnce(Option<&[u8]>) -> Result<Option<Vec<u8>>>,
    ) -> Result<()> {
        if is_placeholder(path) {
            let _ = self.read_document(path).await?;
        }
        let current = fs::read(path).ok();
        match change(current.as_deref())? {
            Some(updated) => {
                if Some(&updated) != current.as_ref() {
                    Inner::write_atomically(&updated, path)?;
                }
            }
            None => {
                if path.exists() {
                    fs::remove_file(path).map_err(|e| JournalStoreError::storage(e.to_string()))?;
                }
            }
        }
        self.note_own_change(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_names() {
        assert_eq!(name_behind_placeholder(".2026-01-01.md.icloud").as_deref(), Some("2026-01-01.md"));
        assert_eq!(name_behind_placeholder(".icloud"), None);
        assert_eq!(name_behind_placeholder("a.md"), None);
        assert_eq!(placeholder_path(Path::new("/j/a.md")), PathBuf::from("/j/.a.md.icloud"));
    }
}
