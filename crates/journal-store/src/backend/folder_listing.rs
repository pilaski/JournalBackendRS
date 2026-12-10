//! What a folder inside a storage provider holds, for browsing to a journal.

use super::{FlatDatedLayout, JournalSettings};
use crate::text::util::standard_compare;

/// A subfolder in a listing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListedFolder {
    /// Its name.
    pub name: String,
    /// Its path from the provider's root.
    pub path: String,
}

/// One folder's contents, as a folder browser needs them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StorageFolderListing {
    /// The folder's path from the provider's root (normalised).
    pub path: String,
    /// Its visible subfolders, in Finder order.
    pub folders: Vec<ListedFolder>,
    /// How many day entries it holds.
    pub entry_count: usize,
    /// Whether it has a `.journal.json`.
    pub has_journal_settings: bool,
}

impl StorageFolderListing {
    /// Whether the folder already is a journal.
    pub fn looks_like_a_journal(&self) -> bool {
        self.entry_count > 0 || self.has_journal_settings
    }

    /// A listing from the names in a folder (`(name, is_folder)`).
    pub fn reading(names: &[(String, bool)], path: &str) -> Self {
        let layout = FlatDatedLayout::default();
        let base = Self::normalised(path);
        let mut folders: Vec<ListedFolder> = names
            .iter()
            .filter(|(name, is_folder)| *is_folder && !name.starts_with('.'))
            .map(|(name, _)| ListedFolder {
                name: name.clone(),
                path: if base.is_empty() { name.clone() } else { format!("{base}/{name}") },
            })
            .collect();
        folders.sort_by(|a, b| standard_compare(&a.name, &b.name));
        Self {
            entry_count: names.iter().filter(|(n, f)| !f && layout.date_for_name(n).is_some()).count(),
            has_journal_settings: names.iter().any(|(n, f)| !f && n == JournalSettings::FILE_NAME),
            path: base,
            folders,
        }
    }

    /// A path with empty components removed: `/a//b/` is `a/b`.
    pub fn normalised(path: &str) -> String {
        path.split('/').filter(|c| !c.is_empty()).collect::<Vec<_>>().join("/")
    }

    /// The parent of a path, or `None` at the root.
    pub fn parent(path: &str) -> Option<String> {
        let normal = Self::normalised(path);
        if normal.is_empty() {
            return None;
        }
        let steps: Vec<&str> = normal.split('/').collect();
        Some(steps[..steps.len() - 1].join("/"))
    }
}
