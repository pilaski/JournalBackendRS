//! Text files in the days folder that are not entries, for adopting.

use std::path::PathBuf;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use journal_store::backend::{entry_adoption, AttachmentLocation, ForeignFile, ForeignFileStore};
use journal_store::{JournalStoreError, Result};

use crate::backend::Inner;
use crate::LocalFolderBackend;

impl LocalFolderBackend {
    /// The file a foreign file names, if it is a plain name and still there.
    fn foreign_path(&self, file: &ForeignFile) -> Result<Option<PathBuf>> {
        let root = self.inner.days_directory()?;
        if file.name.is_empty() || file.name.contains('/') || file.name == "." || file.name == ".." {
            return Ok(None);
        }
        let path = root.join(&file.name);
        Ok(path.exists().then_some(path))
    }
}

#[async_trait]
impl ForeignFileStore for LocalFolderBackend {
    async fn foreign_files(&self) -> Result<Vec<ForeignFile>> {
        let root = self.inner.days_directory()?;
        let names = Inner::names_in(&root).map_err(|e| JournalStoreError::LocationUnavailable { reason: e.to_string() })?;
        let mut files: Vec<ForeignFile> = names
            .into_iter()
            .filter(|n| self.inner.layout.date_for_name(n).is_none())
            .filter(|n| !AttachmentLocation::is_beside_resource(n))
            .filter(|n| entry_adoption::looks_like_text(n))
            .filter_map(|name| {
                let meta = std::fs::metadata(root.join(&name)).ok().filter(|m| m.is_file())?;
                Some(ForeignFile {
                    name,
                    byte_count: Some(meta.len()),
                    modified_at: meta.modified().ok().map(DateTime::<Utc>::from),
                })
            })
            .collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    async fn foreign_file_text(&self, file: &ForeignFile) -> Result<Option<String>> {
        let Some(path) = self.foreign_path(file)? else { return Ok(None) };
        Ok(std::fs::read(path).ok().and_then(|d| String::from_utf8(d).ok()))
    }

    async fn remove_foreign_file(&self, file: &ForeignFile) -> Result<()> {
        let Some(path) = self.foreign_path(file)? else { return Ok(()) };
        std::fs::remove_file(path).map_err(|e| JournalStoreError::storage(e.to_string()))
    }
}
