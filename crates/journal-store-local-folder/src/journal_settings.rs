//! The journal's own settings (`.journal.json`) and a repository manifest.

use std::path::PathBuf;

use async_trait::async_trait;
use journal_store::backend::journal_file::{self, Part};
use journal_store::backend::{
    BackendDescriptor, JournalSettings, JournalSettingsStore, RepositoryManifest, RepositoryStore,
};
use journal_store::{BackendSettings, Result};

use crate::{LocalFolderBackend, LocalFolderKind};

impl LocalFolderBackend {
    /// `.journal.json` in the days folder: the journal's own settings.
    fn settings_path(&self) -> Result<PathBuf> {
        Ok(self.inner.days_directory()?.join(JournalSettings::FILE_NAME))
    }

    /// `.journal.json` at the top: where a repository manifest lives.
    fn root_settings_path(&self) -> Result<PathBuf> {
        Ok(self.inner.require_folder()?.join(JournalSettings::FILE_NAME))
    }

    /// A pages collection's former settings file.
    fn legacy_pages_settings(&self) -> Option<PathBuf> {
        Some(self.inner.directory(&self.inner.arrangement().pages_folder).ok()?.join(".pages.json"))
    }
}

#[async_trait]
impl JournalSettingsStore for LocalFolderBackend {
    async fn journal_settings(&self) -> Option<JournalSettings> {
        let arrangement = self.inner.arrangement();
        if arrangement.is_pages_collection {
            // A pages collection keeps its settings in the repository's
            // manifest, or (formerly) in `.pages.json`.
            let folder = arrangement.pages_folder.join("/");
            if let Some(stated) = journal_file::pages_settings(self.repository_manifest().await.as_ref(), &folder) {
                return Some(stated);
            }
            let legacy = self.legacy_pages_settings()?;
            return JournalSettings::decoded(&std::fs::read(legacy).ok()?);
        }
        let path = self.settings_path().ok()?;
        let data = self.read_document(&path).await.ok().flatten();
        journal_file::journal_settings(data.as_deref())
    }

    async fn write_journal_settings(&self, settings: &JournalSettings) -> Result<()> {
        let arrangement = self.inner.arrangement();
        if arrangement.is_pages_collection {
            let folder = arrangement.pages_folder.join("/");
            let manifest = self.repository_manifest().await.unwrap_or_default();
            self.write_repository_manifest(&journal_file::setting_pages_settings(Some(settings), &manifest, &folder))
                .await?;
            if let Some(legacy) = self.legacy_pages_settings() {
                let _ = std::fs::remove_file(legacy);
            }
            return Ok(());
        }
        let settings = settings.clone();
        self.write_file(&self.settings_path()?, move |current| {
            journal_file::merged(current, Part::Set(Some(settings)), Part::Keep)
        })
        .await
    }

    async fn remove_journal_settings(&self) -> Result<()> {
        if self.inner.arrangement().is_pages_collection {
            let blank = BackendDescriptor::new(LocalFolderKind::kind_name(), BackendSettings::default());
            return self.write_journal_settings(&JournalSettings::describing(&blank, None)).await;
        }
        self.write_file(&self.settings_path()?, |current| journal_file::merged(current, Part::Set(None), Part::Keep)).await
    }
}

#[async_trait]
impl RepositoryStore for LocalFolderBackend {
    async fn repository_manifest(&self) -> Option<RepositoryManifest> {
        if let Ok(path) = self.root_settings_path() {
            let data = self.read_document(&path).await.ok().flatten();
            if let Some(stated) = journal_file::repository(data.as_deref()) {
                return Some(stated);
            }
        }
        // Formerly a file of its own.
        let legacy = self.inner.require_folder().ok()?.join(RepositoryManifest::FILE_NAME);
        RepositoryManifest::decoded(&std::fs::read(legacy).ok()?)
    }

    async fn write_repository_manifest(&self, manifest: &RepositoryManifest) -> Result<()> {
        let path = self.root_settings_path()?;
        let manifest = manifest.clone();
        self.write_file(&path, move |current| journal_file::merged(current, Part::Keep, Part::Set(Some(manifest)))).await?;
        if let Ok(root) = self.inner.require_folder() {
            let _ = std::fs::remove_file(root.join(RepositoryManifest::FILE_NAME));
        }
        Ok(())
    }
}
