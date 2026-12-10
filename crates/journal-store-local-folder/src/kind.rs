//! The local-folder kind: its settings schema, and how to make one.

use std::sync::Arc;

use async_trait::async_trait;
use journal_store::backend::{
    AttachmentLocation, BackendKind, BackendSettings, BackendSettingsSchema, Field, FieldKind, FolderReference,
    JournalBackendType, SettingValue, StorageFolderListing,
};
use journal_store::configuration::SecretStore;
use journal_store::{JournalBackend, JournalStoreError, Result};

use crate::access::{FolderAccess, PlainFolderAccess};
use crate::LocalFolderBackend;

/// The local-folder kind of backend, for a [`BackendRegistry`].
///
/// [`BackendRegistry`]: journal_store::BackendRegistry
///
/// `LocalFolderKind::default()` uses folders by path; [`with_access`]
/// hands every backend it makes a platform [`FolderAccess`] (on Apple
/// platforms, `journal-store-apple`'s).
///
/// [`with_access`]: LocalFolderKind::with_access
#[derive(Clone)]
pub struct LocalFolderKind {
    access: Arc<dyn FolderAccess>,
}

impl Default for LocalFolderKind {
    fn default() -> Self {
        Self { access: Arc::new(PlainFolderAccess) }
    }
}

impl std::fmt::Debug for LocalFolderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalFolderKind").finish_non_exhaustive()
    }
}

impl LocalFolderKind {
    /// A kind whose backends get at their folders through `access`.
    pub fn with_access(access: Arc<dyn FolderAccess>) -> Self {
        Self { access }
    }

    /// The registered name, shared with the Swift app.
    pub const KIND: &'static str = "local-folder";
    /// The setting holding the journal's folder.
    pub const FOLDER_KEY: &'static str = "folder";
    /// The setting holding the resources subfolder.
    pub const ATTACHMENT_FOLDER_KEY: &'static str = "attachmentFolder";

    /// The registered name, as a [`BackendKind`].
    pub fn kind_name() -> BackendKind {
        BackendKind::new(Self::KIND)
    }

    /// The settings a local folder asks for.
    pub fn schema() -> BackendSettingsSchema {
        BackendSettingsSchema::new(vec![
            Field::new(Self::FOLDER_KEY, "Journal Folder", FieldKind::Folder).help(
                "One Markdown file per day is kept here, named 2026-09-09.md. Existing files with other names are left alone.",
            ),
            Field::new(Self::ATTACHMENT_FOLDER_KEY, "Resources Subfolder", FieldKind::Text)
                .help(
                    "Where pictures, PDFs and web pages added to a note are kept, inside the journal folder. \
                     Leave empty to keep them beside the entries themselves. Kept with the journal, so opening \
                     it on another device finds the same folder.",
                )
                .optional()
                .default_value(SettingValue::Text(AttachmentLocation::DEFAULT_SUBFOLDER.to_owned()))
                .describing_the_journal()
                .new_journal_value(SettingValue::Text(AttachmentLocation::NEW_JOURNAL_SUBFOLDER.to_owned())),
            AttachmentLocation::placement_field(),
            AttachmentLocation::page_placement_field(),
        ])
    }

    /// The journal folder `path` steps below the provider's folder.
    fn descend(provider: &BackendSettings, path: &str, journal_settings: &BackendSettings) -> Result<BackendSettings> {
        let base = provider
            .get(Self::FOLDER_KEY)
            .and_then(SettingValue::folder_value)
            .ok_or_else(|| JournalStoreError::invalid(Self::FOLDER_KEY, "no folder has been chosen"))?;
        let mut composed = journal_settings.clone();
        let steps: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if steps.is_empty() {
            composed.set(Self::FOLDER_KEY, Some(SettingValue::Folder(base.clone())));
            return Ok(composed);
        }
        let mut url = base.url.clone();
        {
            let mut segments =
                url.path_segments_mut().map_err(|_| JournalStoreError::invalid(Self::FOLDER_KEY, "is not a folder"))?;
            segments.pop_if_empty();
            segments.extend(&steps);
            segments.push("");
        }
        let joined = steps.join("/");
        let subpath = if base.subpath.is_empty() { joined } else { format!("{}/{joined}", base.subpath) };
        composed.set(
            Self::FOLDER_KEY,
            Some(SettingValue::Folder(FolderReference { url, bookmark: base.bookmark.clone(), subpath })),
        );
        Ok(composed)
    }
}

#[async_trait]
impl JournalBackendType for LocalFolderKind {
    fn kind(&self) -> BackendKind {
        Self::kind_name()
    }

    fn display_name(&self) -> String {
        "Local Folder".to_owned()
    }

    fn summary(&self) -> String {
        "Markdown files in a folder on this device. No syncing, no account.".to_owned()
    }

    fn settings_schema(&self) -> BackendSettingsSchema {
        Self::schema()
    }

    fn make(&self, settings: &BackendSettings, _secrets: Arc<dyn SecretStore>) -> Result<Arc<dyn JournalBackend>> {
        let reference = settings
            .require(Self::FOLDER_KEY, "no folder has been chosen")?
            .folder_value()
            .ok_or_else(|| JournalStoreError::invalid(Self::FOLDER_KEY, "is not a folder"))?;
        let backend = LocalFolderBackend::new(
            reference.clone(),
            AttachmentLocation::from_settings(settings, Self::ATTACHMENT_FOLDER_KEY),
        );
        Ok(Arc::new(backend.with_access(self.access.clone())))
    }

    fn settings_for_provider(
        &self,
        provider: &BackendSettings,
        path: &str,
        journal_settings: &BackendSettings,
    ) -> Result<BackendSettings> {
        Self::descend(provider, path, journal_settings)
    }

    async fn folders(&self, provider: &BackendSettings, path: &str, _secrets: Arc<dyn SecretStore>) -> Result<StorageFolderListing> {
        let composed = Self::descend(provider, path, &BackendSettings::default())?;
        let reference = composed
            .get(Self::FOLDER_KEY)
            .and_then(SettingValue::folder_value)
            .ok_or_else(|| JournalStoreError::invalid(Self::FOLDER_KEY, "no folder has been chosen"))?;
        let folder = reference
            .path()
            .ok_or_else(|| JournalStoreError::LocationUnavailable { reason: "It is not a folder on this device.".to_owned() })?;
        let entries = std::fs::read_dir(&folder).map_err(|_| JournalStoreError::LocationUnavailable {
            reason: format!("{} could not be read.", reference.display_name()),
        })?;
        let names: Vec<(String, bool)> = entries
            .filter_map(|e| e.ok())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.file_type().map(|t| t.is_dir()).unwrap_or(false)))
            .collect();
        Ok(StorageFolderListing::reading(&names, path))
    }
}
