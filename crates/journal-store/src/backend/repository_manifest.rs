//! A folder that holds several journals: `.repository.json`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::{JournalSettings, Result};

/// One journal (or pages folder) a repository lists.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ManifestJournal {
    /// The folder, relative to the repository.
    pub folder: String,
    /// Its name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its settings, kept here instead of in a file of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<JournalSettings>,
}

impl ManifestJournal {
    /// A journal in `folder`.
    pub fn new(folder: impl Into<String>) -> Self {
        Self { folder: folder.into(), name: None, settings: None }
    }
}

/// What a repository -- a folder holding several journals -- says about
/// itself: its journals, its pages folders, and how the app shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryManifest {
    /// The journals in the repository.
    #[serde(default)]
    pub journals: Vec<ManifestJournal>,
    /// The primary pages folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages_folder: Option<String>,
    /// Further pages folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_folders: Option<Vec<ManifestJournal>>,
    /// The primary pages folder's settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<JournalSettings>,
    /// The repository's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Its colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
    /// Whether it shows in the sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shows_in_sidebar: Option<bool>,
    /// Favourite pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub favorites: Option<Vec<String>>,
    /// Pinned pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<Vec<String>>,
}

impl RepositoryManifest {
    /// The manifest's file name.
    pub const FILE_NAME: &'static str = ".repository.json";

    /// With `folder` added (or replaced) among the pages folders.
    pub fn adding_page_folder(&self, folder: ManifestJournal) -> Self {
        let mut copy = self.clone();
        let list = copy.page_folders.get_or_insert_with(Vec::new);
        match list.iter_mut().find(|f| f.folder == folder.folder) {
            Some(existing) => *existing = folder,
            None => list.push(folder),
        }
        copy
    }

    /// Without pages folder `folder`.
    pub fn removing_page_folder(&self, folder: &str) -> Self {
        let mut copy = self.clone();
        if let Some(list) = copy.page_folders.as_mut() {
            list.retain(|f| f.folder != folder);
        }
        copy
    }

    /// Every folder a journal or pages folder already uses.
    pub fn taken_folders(&self) -> Vec<String> {
        let mut folders: Vec<String> = self.journals.iter().map(|j| j.folder.clone()).collect();
        folders.extend(self.page_folders.iter().flatten().map(|f| f.folder.clone()));
        folders.extend(self.pages_folder.clone());
        folders
    }

    /// Whether the repository holds journals of its own.
    pub fn is_shared(&self) -> bool {
        !self.journals.is_empty()
    }

    /// Whether the manifest says nothing worth a file.
    pub fn is_empty(&self) -> bool {
        self.journals.is_empty()
            && self.pages_folder.as_deref().unwrap_or("").is_empty()
            && self.page_folders.as_ref().map_or(true, Vec::is_empty)
            && self.favorites.as_ref().map_or(true, Vec::is_empty)
            && self.pinned.as_ref().map_or(true, Vec::is_empty)
            && self.pages.is_none()
            && self.name.is_none()
            && self.tint.is_none()
            && self.shows_in_sidebar != Some(true)
    }

    /// The manifest as bytes, in the Swift app's format.
    pub fn encoded(&self) -> Result<Vec<u8>> {
        Ok(crate::swift_json::to_pretty_sorted(self)?)
    }

    /// Reads a manifest.
    pub fn decoded(data: &[u8]) -> Option<Self> {
        serde_json::from_slice(data).ok()
    }

    /// Without journal `folder`.
    pub fn removing(&self, folder: &str) -> Self {
        let mut copy = self.clone();
        copy.journals.retain(|j| j.folder != folder);
        copy
    }

    /// With `journal` added (or replaced).
    pub fn adding(&self, journal: ManifestJournal) -> Self {
        let mut copy = self.clone();
        match copy.journals.iter_mut().find(|j| j.folder == journal.folder) {
            Some(existing) => *existing = journal,
            None => copy.journals.push(journal),
        }
        copy
    }
}

/// A backend that can read and write a repository manifest.
#[async_trait]
pub trait RepositoryStore: Send + Sync {
    /// The manifest, if there is one.
    async fn repository_manifest(&self) -> Option<RepositoryManifest>;
    /// Saves the manifest.
    async fn write_repository_manifest(&self, manifest: &RepositoryManifest) -> Result<()>;
}
