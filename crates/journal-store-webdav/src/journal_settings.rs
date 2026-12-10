//! The journal's own settings (`.journal.json`) and the repository manifest
//! kept beside them on the server.
//!
//! Settings files are read fresh from the server whenever it is reachable
//! (they are small and another device may have just changed them), and a
//! clash on one is merged key by key during sync.

use async_trait::async_trait;
use journal_store::backend::journal_file::{self, Part};
use journal_store::backend::{BackendDescriptor, BackendKind, JournalArrangement, JournalSettings, JournalSettingsStore, RepositoryManifest, RepositoryStore};
use journal_store::{BackendSettings, JournalStoreError, Result};

use crate::WebDavBackend;

impl WebDavBackend {
    /// `.journal.json` in the days folder: the journal's own settings.
    pub(crate) fn settings_path(&self) -> String {
        JournalArrangement::path(JournalSettings::FILE_NAME, &self.arrangement().days_folder)
    }

    pub(crate) fn is_journal_settings_path(&self, path: &str) -> bool {
        path == self.settings_path()
    }

    /// A pages collection's former settings file.
    fn legacy_pages_settings_path(&self) -> String {
        JournalArrangement::path(".pages.json", &self.arrangement().pages_folder)
    }

    /// The bytes at `path`: held, else fresh from the server, else the copy.
    pub(crate) async fn fresh_data(&self, path: &str) -> Option<Vec<u8>> {
        if let Some(held) = self.pending_data(path) {
            return Some(held);
        }
        if let Some(dav) = self.live_client() {
            match dav.get_data(&self.url_for_path(path)).await {
                Ok(fetched) => {
                    if let Some(mirror) = self.mirror() {
                        let _ = mirror.store(&fetched.data, path, fetched.etag.as_deref(), fetched.modified);
                    }
                    return Some(fetched.data);
                }
                Err(JournalStoreError::LocationUnavailable { .. }) => {
                    if let Some(mirror) = self.mirror() {
                        let _ = mirror.remove(path);
                    }
                    return None;
                }
                Err(_) => {}
            }
        }
        self.copy_data(path)
    }

    /// Rewrites the file at `path` through `change`; deletes it when
    /// `change` leaves nothing.
    async fn rewrite(&self, path: &str, change: impl FnOnce(Option<&[u8]>) -> Result<Option<Vec<u8>>>) -> Result<()> {
        let current = self.fresh_data(path).await;
        match change(current.as_deref())? {
            Some(updated) => {
                if Some(&updated) == current.as_ref() {
                    return Ok(());
                }
                self.hold(&updated, path);
                // Held either way; sync merges it if the server's changed.
                let _ = self.send(path, None).await;
            }
            None if current.is_some() => self.delete_at(path).await,
            None => {}
        }
        Ok(())
    }
}

#[async_trait]
impl JournalSettingsStore for WebDavBackend {
    async fn journal_settings(&self) -> Option<JournalSettings> {
        let arrangement = self.arrangement();
        if arrangement.is_pages_collection {
            let folder = arrangement.pages_folder.join("/");
            if let Some(stated) = journal_file::pages_settings(self.repository_manifest().await.as_ref(), &folder) {
                return Some(stated);
            }
            let legacy = self.read_data(&self.legacy_pages_settings_path()).await.ok().flatten()?;
            return JournalSettings::decoded(&legacy);
        }
        journal_file::journal_settings(self.fresh_data(&self.settings_path()).await.as_deref())
    }

    async fn write_journal_settings(&self, settings: &JournalSettings) -> Result<()> {
        let arrangement = self.arrangement();
        if arrangement.is_pages_collection {
            let folder = arrangement.pages_folder.join("/");
            let manifest = self.repository_manifest().await.unwrap_or_default();
            self.write_repository_manifest(&journal_file::setting_pages_settings(Some(settings), &manifest, &folder)).await?;
            let legacy = self.legacy_pages_settings_path();
            if self.fresh_data(&legacy).await.is_some() {
                self.delete_at(&legacy).await;
            }
            return Ok(());
        }
        let settings = settings.clone();
        self.rewrite(&self.settings_path(), move |current| journal_file::merged(current, Part::Set(Some(settings)), Part::Keep))
            .await
    }

    async fn remove_journal_settings(&self) -> Result<()> {
        if self.arrangement().is_pages_collection {
            let blank = BackendDescriptor::new(BackendKind::new(Self::KIND), BackendSettings::default());
            return self.write_journal_settings(&JournalSettings::describing(&blank, None)).await;
        }
        self.rewrite(&self.settings_path(), |current| journal_file::merged(current, Part::Set(None), Part::Keep)).await
    }
}

#[async_trait]
impl RepositoryStore for WebDavBackend {
    async fn repository_manifest(&self) -> Option<RepositoryManifest> {
        if let Some(stated) = journal_file::repository(self.fresh_data(JournalSettings::FILE_NAME).await.as_deref()) {
            return Some(stated);
        }
        // Formerly a file of its own.
        RepositoryManifest::decoded(&self.fresh_data(RepositoryManifest::FILE_NAME).await?)
    }

    async fn write_repository_manifest(&self, manifest: &RepositoryManifest) -> Result<()> {
        let manifest = manifest.clone();
        self.rewrite(JournalSettings::FILE_NAME, move |current| journal_file::merged(current, Part::Keep, Part::Set(Some(manifest))))
            .await?;
        if self.fresh_data(RepositoryManifest::FILE_NAME).await.is_some() {
            self.delete_at(RepositoryManifest::FILE_NAME).await;
        }
        Ok(())
    }
}
