//! Pages: Markdown files that are not days.

use async_trait::async_trait;
use chrono::Utc;
use journal_store::backend::{JournalArrangement, JournalPage, PageDocument, PageNaming, PageStore};
use journal_store::text::util::standard_compare;
use journal_store::{EntryMetadata, EntryRevision, JournalStoreError, Result, SaveIntent};

use crate::backend::CreateFailure;
use crate::client::WebDavClient;
use crate::multistatus::DavResource;
use crate::WebDavBackend;

impl WebDavBackend {
    /// The resources in `folder`, each with its folder; a missing subfolder
    /// lists as empty.
    pub(crate) async fn listing_of(&self, folder: &[String], dav: &WebDavClient) -> Result<Vec<(Vec<String>, DavResource)>> {
        match dav.list(&self.collection(folder)).await {
            Ok(listed) => Ok(listed.into_iter().map(|r| (folder.to_vec(), r)).collect()),
            Err(JournalStoreError::LocationUnavailable { .. }) if !folder.is_empty() => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn is_page_path(&self, path: &str) -> bool {
        self.page_name_at(path).is_some()
    }

    /// The page a journal path is the file of.
    pub(crate) fn page_name_at(&self, path: &str) -> Option<String> {
        let mut parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(str::to_owned).collect();
        let name = parts.pop()?;
        let is_page = PageNaming::is_page(&name)
            && !name.starts_with('.')
            && journal_store::backend::EntryLayout::date_for_relative_path(&self.inner.layout, std::slice::from_ref(&name)).is_none()
            && parts == self.arrangement().folder_of_page(&name);
        is_page.then_some(name)
    }

    /// The journal path of the page named `name`.
    pub(crate) fn page_path(&self, name: &str) -> Option<String> {
        let usable = PageNaming::is_page(name)
            && !name.contains('/')
            && !name.starts_with('.')
            && journal_store::backend::EntryLayout::date_for_relative_path(&self.inner.layout, &[name.to_owned()]).is_none();
        usable.then(|| JournalArrangement::path(name, self.arrangement().folder_of_page(name)))
    }

    fn offline_pages(&self) -> Vec<JournalPage> {
        let known = self.mirror().map(|m| m.known_paths()).unwrap_or_default();
        let listed = known
            .into_iter()
            .filter(|p| !self.is_queued_for_deletion(p))
            .filter_map(|path| {
                let name = self.page_name_at(&path)?;
                let record = self.mirror().and_then(|m| m.record(&path));
                Some(JournalPage {
                    name,
                    metadata: self.metadata_at(&path, record.as_ref().map(|r| r.byte_count), record.and_then(|r| r.modified)),
                })
            })
            .collect();
        self.sorted(self.with_unsent(listed))
    }

    /// Adds the pages written here and not sent yet.
    fn with_unsent(&self, mut listed: Vec<JournalPage>) -> Vec<JournalPage> {
        for path in self.unsent_paths() {
            let Some(name) = self.page_name_at(&path) else { continue };
            if listed.iter().any(|p| p.name == name) {
                continue;
            }
            let size = self.pending_data(&path).map(|d| d.len() as u64);
            listed.push(JournalPage { name, metadata: self.metadata_at(&path, size, Some(Utc::now())) });
        }
        listed
    }

    fn sorted(&self, mut pages: Vec<JournalPage>) -> Vec<JournalPage> {
        pages.sort_by(|a, b| standard_compare(&a.name, &b.name));
        pages
    }

    fn document(&self, name: &str, text: String, modified: Option<chrono::DateTime<Utc>>) -> PageDocument {
        let path = self.page_path(name).unwrap_or_else(|| name.to_owned());
        let metadata = self.metadata_at(&path, Some(text.len() as u64), modified);
        PageDocument { page: JournalPage { name: name.to_owned(), metadata }, text }
    }
}

#[async_trait]
impl PageStore for WebDavBackend {
    async fn pages(&self) -> Result<Vec<JournalPage>> {
        let Some(dav) = self.live_client() else { return Ok(self.offline_pages()) };
        let arrangement = self.arrangement();
        let mut resources = self.listing_of(&arrangement.pages_folder, &dav).await?;
        if arrangement.days_folder != arrangement.pages_folder {
            let days = dav.list(&self.collection(&arrangement.days_folder)).await.unwrap_or_default();
            resources.extend(days.into_iter().map(|r| (arrangement.days_folder.clone(), r)));
        }
        let mut paths = std::collections::BTreeSet::new();
        let mut found = Vec::new();
        for (folder, resource) in resources.into_iter().filter(|(_, r)| !r.is_collection) {
            let Some(file) = Self::filename_of(&resource.href) else { continue };
            let path = JournalArrangement::path(&file, &folder);
            let Some(name) = self.page_name_at(&path) else { continue };
            if self.is_queued_for_deletion(&path) {
                continue;
            }
            if let Some(mirror) = self.mirror() {
                let _ = mirror.note(&path, resource.etag.as_deref(), resource.last_modified, resource.content_length);
            }
            found.push(JournalPage { name, metadata: self.metadata_at(&path, resource.content_length, resource.last_modified) });
            paths.insert(path);
        }
        if let Some(mirror) = self.mirror() {
            let _ = mirror.keep_only(&paths, |p| self.is_page_path(p));
        }
        Ok(self.sorted(self.with_unsent(found)))
    }

    async fn page(&self, name: &str) -> Result<Option<PageDocument>> {
        let Some(path) = self.page_path(name) else { return Ok(None) };
        if let Some(draft) = self.pending_text(&path) {
            return Ok(Some(self.document(name, draft, Some(Utc::now()))));
        }
        let Ok(Some(text)) = self.read(&path).await else { return Ok(None) };
        let modified = self.mirror().and_then(|m| m.record(&path)).and_then(|r| r.modified);
        Ok(Some(self.document(name, text, modified)))
    }

    async fn create_page(&self, name: &str, text: &str) -> Result<PageDocument> {
        let path = self.page_path(name).ok_or_else(|| JournalStoreError::invalid("page name", "is not a name this journal can use"))?;
        match self.create_at(text, &path).await {
            Ok(()) => Ok(self.document(name, text.to_owned(), Some(Utc::now()))),
            Err(CreateFailure::AlreadyThere) => Err(JournalStoreError::StorageFailure(format!("A page called {name} is already here."))),
            Err(CreateFailure::Failed(error)) => Err(error),
        }
    }

    async fn write_page(&self, text: &str, name: &str, expecting: Option<&EntryRevision>) -> Result<EntryMetadata> {
        let path = self.page_path(name).ok_or_else(|| JournalStoreError::StorageFailure("That page is no longer here.".to_owned()))?;
        self.write_at(text, &path, expecting, SaveIntent::Commit).await
    }

    async fn delete_page(&self, name: &str) -> Result<()> {
        if let Some(path) = self.page_path(name) {
            self.delete_at(&path).await;
        }
        Ok(())
    }
}
