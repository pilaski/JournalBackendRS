//! Pages: notes with a title, beside the days (or in a folder of their own).

use std::collections::HashSet;
use std::path::PathBuf;

use async_trait::async_trait;
use journal_store::backend::{JournalPage, PageDocument, PageNaming, PageStore};
use journal_store::text::util::standard_compare;
use journal_store::{EntryMetadata, EntryRevision, JournalStoreError, Result};

use crate::backend::Inner;
use crate::coordination::{exists_or_is_coming, name_behind_placeholder};
use crate::LocalFolderBackend;

impl LocalFolderBackend {
    /// The file of page `name`, or `None` for a name that cannot be a page
    /// (hidden, a path, not Markdown, or a day's name).
    fn page_path(&self, name: &str) -> Option<PathBuf> {
        if !PageNaming::is_page(name) || name.contains('/') || name.starts_with('.') {
            return None;
        }
        if self.inner.layout.date_for_name(name).is_some() {
            return None;
        }
        let arrangement = self.inner.arrangement();
        Some(self.inner.directory(arrangement.folder_of_page(name)).ok()?.join(name))
    }
}

#[async_trait]
impl PageStore for LocalFolderBackend {
    async fn pages(&self) -> Result<Vec<JournalPage>> {
        let inner = &self.inner;
        let arrangement = inner.arrangement();
        let unavailable = |e: std::io::Error| JournalStoreError::LocationUnavailable { reason: e.to_string() };
        let pages_directory = inner.directory(&arrangement.pages_folder)?;
        let mut names: Vec<String> = if arrangement.pages_folder.is_empty() || pages_directory.exists() {
            Inner::names_in(&pages_directory).map_err(unavailable)?.into_iter().filter(|n| arrangement.owns(n, false)).collect()
        } else {
            Vec::new()
        };
        if arrangement.days_folder != arrangement.pages_folder {
            let days = Inner::names_in(&inner.days_directory()?).unwrap_or_default();
            names.extend(days.into_iter().filter(|n| arrangement.owns(n, true)));
        }

        let present: HashSet<String> = names.iter().cloned().collect();
        let mut coming = HashSet::new();
        let names: Vec<String> = names
            .into_iter()
            .filter_map(|name| match name_behind_placeholder(&name) {
                None => Some(name),
                Some(real) if present.contains(&real) => None,
                Some(real) => {
                    coming.insert(real.clone());
                    Some(real)
                }
            })
            .collect();

        let mut pages: Vec<JournalPage> = names
            .into_iter()
            .filter(|n| inner.layout.date_for_name(n).is_none() && PageNaming::is_page(n))
            .filter_map(|name| {
                let path = self.page_path(&name)?;
                if coming.contains(&name) {
                    return Some(JournalPage { name, metadata: EntryMetadata::default() });
                }
                if !path.is_file() {
                    return None;
                }
                Some(JournalPage { metadata: Inner::metadata_at(&path), name })
            })
            .collect();
        pages.sort_by(|a, b| standard_compare(&a.name, &b.name));
        Ok(pages)
    }

    async fn page(&self, name: &str) -> Result<Option<PageDocument>> {
        let Some(path) = self.page_path(name) else { return Ok(None) };
        let Some(data) = self.read_document(&path).await? else { return Ok(None) };
        let Ok(text) = String::from_utf8(data) else { return Ok(None) };
        Ok(Some(PageDocument { page: JournalPage { name: name.to_owned(), metadata: Inner::metadata_at(&path) }, text }))
    }

    async fn create_page(&self, name: &str, text: &str) -> Result<PageDocument> {
        let path = self.page_path(name).ok_or_else(|| JournalStoreError::invalid("page name", "is not a name this journal can use"))?;
        self.create_document(text.as_bytes(), &path, || {
            JournalStoreError::storage(format!("A page called {} already exists here.", PageNaming::title(name)))
        })?;
        Ok(PageDocument {
            page: JournalPage { name: name.to_owned(), metadata: Inner::metadata_at(&path) },
            text: text.to_owned(),
        })
    }

    async fn write_page(&self, text: &str, name: &str, expecting: Option<&EntryRevision>) -> Result<EntryMetadata> {
        match self.page_path(name) {
            Some(path) if exists_or_is_coming(&path) => self.write_document(text.as_bytes(), &path, expecting),
            _ => Err(JournalStoreError::storage("That page is no longer here.")),
        }
    }

    async fn delete_page(&self, name: &str) -> Result<()> {
        match self.page_path(name) {
            Some(path) if exists_or_is_coming(&path) => self.delete_document(&path),
            _ => Ok(()),
        }
    }
}
