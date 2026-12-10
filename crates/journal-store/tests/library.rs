//! The library over a simple in-memory backend: opening, the summary cache,
//! open-today, saving with history, search and backlinks.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use journal_store::backend::{BackendKind, BackendSettings, BackendSettingsSchema, JournalBackendType};
use journal_store::configuration::{InMemoryConfigurationStore, InMemorySecretStore, SecretStore};
use journal_store::library::{JournalLibrary, LibraryOptions};
use journal_store::{
    BackendCapabilities, BackendDescriptor, BackendRegistry, CalendarDate, EntryId, EntryMetadata, EntryQuery, EntryRevision,
    EntrySummary, JournalBackend, JournalEntry, JournalStoreError, Result, SaveIntent,
};

/// Days in memory; the revision is a write counter.
#[derive(Default)]
struct MemoryBackend {
    days: Mutex<BTreeMap<CalendarDate, (String, u64)>>,
}

impl MemoryBackend {
    fn metadata(revision: u64) -> EntryMetadata {
        EntryMetadata { revision: Some(EntryRevision(revision.to_string())), ..EntryMetadata::default() }
    }
}

#[async_trait]
impl JournalBackend for MemoryBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }

    async fn close(&self) {}

    async fn summaries(&self) -> Result<Vec<EntrySummary>> {
        let days = self.days.lock().unwrap();
        Ok(days
            .iter()
            .map(|(date, (_, revision))| EntrySummary::new(EntryId::new(date.iso8601()), *date).with_metadata(Self::metadata(*revision)))
            .collect())
    }

    async fn entry(&self, id: &EntryId) -> Result<JournalEntry> {
        let date = CalendarDate::parse_iso8601(id.as_str()).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))?;
        self.entry_on(date).await?.ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))
    }

    async fn entry_on(&self, date: CalendarDate) -> Result<Option<JournalEntry>> {
        let days = self.days.lock().unwrap();
        Ok(days.get(&date).map(|(text, revision)| JournalEntry {
            id: EntryId::new(date.iso8601()),
            date,
            text: text.clone(),
            metadata: Self::metadata(*revision),
        }))
    }

    async fn create(&self, date: CalendarDate, text: &str) -> Result<JournalEntry> {
        {
            let mut days = self.days.lock().unwrap();
            if days.contains_key(&date) {
                return Err(JournalStoreError::EntryAlreadyExists(date));
            }
            days.insert(date, (text.to_owned(), 1));
        }
        Ok(self.entry_on(date).await?.unwrap())
    }

    async fn write(&self, text: &str, id: &EntryId, expecting: Option<&EntryRevision>, _: SaveIntent) -> Result<EntryMetadata> {
        let date = CalendarDate::parse_iso8601(id.as_str()).unwrap();
        let mut days = self.days.lock().unwrap();
        let (current, revision) = days.get_mut(&date).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))?;
        if expecting.is_some_and(|e| e.0 != revision.to_string()) {
            return Err(JournalStoreError::Conflict { expected: expecting.cloned(), actual: None });
        }
        *current = text.to_owned();
        *revision += 1;
        Ok(Self::metadata(*revision))
    }

    async fn delete(&self, id: &EntryId) -> Result<()> {
        let date = CalendarDate::parse_iso8601(id.as_str()).unwrap();
        self.days.lock().unwrap().remove(&date);
        Ok(())
    }
}

/// A kind handing out one shared memory backend.
struct MemoryKind(Arc<MemoryBackend>);

#[async_trait]
impl JournalBackendType for MemoryKind {
    fn kind(&self) -> BackendKind {
        BackendKind::new("memory")
    }
    fn display_name(&self) -> String {
        "Memory".into()
    }
    fn summary(&self) -> String {
        "In memory".into()
    }
    fn settings_schema(&self) -> BackendSettingsSchema {
        BackendSettingsSchema::new(Vec::new())
    }
    fn make(&self, _: &BackendSettings, _: Arc<dyn SecretStore>) -> Result<Arc<dyn JournalBackend>> {
        Ok(self.0.clone())
    }
}

fn library(history: Option<&std::path::Path>) -> (JournalLibrary, Arc<MemoryBackend>, BackendDescriptor) {
    let backend = Arc::new(MemoryBackend::default());
    let mut registry = BackendRegistry::new(Arc::new(InMemorySecretStore::default()));
    registry.register(MemoryKind(backend.clone()));
    let options = LibraryOptions {
        history_directory: history.map(|p| p.to_path_buf()),
        today: Arc::new(|| CalendarDate::new(2026, 9, 9)),
        ..LibraryOptions::default()
    };
    let library = JournalLibrary::new(registry, Arc::new(InMemoryConfigurationStore::new(None)), options);
    let journal = BackendDescriptor::new(BackendKind::new("memory"), BackendSettings::default());
    (library, backend, journal)
}

#[tokio::test]
async fn opens_a_journal_and_creates_today() {
    let (library, _, journal) = library(None);
    assert!(matches!(library.entry_for_today().await, Err(JournalStoreError::NotOpen)));
    library.activate(journal.clone(), true).await.unwrap();
    assert_eq!(library.active_descriptor().await.map(|d| d.id), Some(journal.id));

    let today = library.entry_for_today().await.unwrap();
    assert_eq!(today.text, "# 2026-09-09\n\n");
    // Opening today again finds it rather than making another.
    assert_eq!(library.entry_for_today().await.unwrap().id, today.id);
    assert_eq!(library.summaries().await.len(), 1);
}

#[tokio::test]
async fn previews_come_from_saves_and_digests() {
    let (library, backend, journal) = library(None);
    backend.days.lock().unwrap().insert(CalendarDate::new(2026, 9, 1), ("# Old day\n\nSee [[2026-09-09]] #trip\n".into(), 1));
    library.activate(journal, true).await.unwrap();

    // The backend lists bare dates; reading fills the preview in.
    assert_eq!(library.summaries().await[0].title, None);
    assert_eq!(library.fill_in_missing_previews(8).await, 1);
    let row = library.summaries().await[0].clone();
    assert_eq!(row.title.as_deref(), Some("Old day"));
    assert_eq!(row.tags, ["trip"]);
    assert_eq!(library.backlinks(CalendarDate::new(2026, 9, 9)).await.len(), 1);
    // A second refresh reuses the digest: nothing left to read.
    library.refresh().await.unwrap();
    assert_eq!(library.summaries().await[0].title.as_deref(), Some("Old day"));
    assert_eq!(library.fill_in_missing_previews(8).await, 0);

    let found = library.search(&EntryQuery::text("trip")).await.unwrap();
    assert_eq!(found.len(), 1);
}

#[tokio::test]
async fn committing_saves_keep_history() {
    let history = tempfile::tempdir().unwrap();
    let (library, _, journal) = library(Some(history.path()));
    library.activate(journal, true).await.unwrap();
    let today = library.entry_for_today().await.unwrap();

    let metadata = library.save("# First\n", &today.id, today.metadata.revision.as_ref(), SaveIntent::Commit).await.unwrap();
    library.save("# Second\n", &today.id, metadata.revision.as_ref(), SaveIntent::Commit).await.unwrap();
    assert_eq!(library.summaries().await[0].title.as_deref(), Some("Second"));

    let versions = library.versions(&today.id).await;
    assert_eq!(versions.len(), 2);
    assert_eq!(library.text_of_version(&versions[0]).await.as_deref(), Some("# Second\n"));

    // A stale save is refused, not silently written.
    let stale = library.save("# Third\n", &today.id, metadata.revision.as_ref(), SaveIntent::Commit).await;
    assert!(matches!(stale, Err(JournalStoreError::Conflict { .. })));
}

#[tokio::test]
async fn restores_the_journal_open_last_time() {
    let (library, _, journal) = library(None);
    library.add_journal(journal.clone()).await.unwrap();
    assert!(library.restore().await.unwrap());
    assert_eq!(library.active_descriptor().await.map(|d| d.id), Some(journal.id));

    library.rename_journal(journal.id, Some("  Travel ")).await.unwrap();
    assert_eq!(library.active_descriptor().await.and_then(|d| d.name).as_deref(), Some("Travel"));
    assert_eq!(library.remove_journal(journal.id).await.unwrap(), None);
    assert!(!library.is_open().await);
}
