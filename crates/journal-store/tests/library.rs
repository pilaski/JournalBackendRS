//! The library over a simple in-memory backend: opening, the summary cache,
//! open-today, saving with history, search and backlinks.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use journal_store::backend::local_store::SyncEvent;
use journal_store::backend::{
    BackendKind, BackendSettings, BackendSettingsSchema, ConflictChoice, HeldFile, JournalBackendType, SyncConflict, SyncReport,
    SyncState, SyncingStore,
};
use journal_store::configuration::{InMemoryConfigurationStore, InMemorySecretStore, SecretStore};
use journal_store::library::{JournalLibrary, LibraryOptions};
use journal_store::{
    BackendCapabilities, BackendDescriptor, BackendRegistry, CalendarDate, EntryId, EntryMetadata, EntryQuery, EntryRevision,
    EntrySummary, JournalBackend, JournalEntry, JournalStoreError, Result, SaveIntent,
};

/// Days in memory; the revision is a write counter. Listing and syncing
/// can be made slow, to test what goes on meanwhile.
#[derive(Default)]
struct MemoryBackend {
    days: Mutex<BTreeMap<CalendarDate, (String, u64)>>,
    listing_delay: Mutex<Duration>,
    sync_delay: Duration,
    syncs: AtomicUsize,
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
        let delay = *self.listing_delay.lock().unwrap();
        tokio::time::sleep(delay).await;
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

    fn as_syncing_store(&self) -> Option<&dyn SyncingStore> {
        Some(self)
    }
}

#[async_trait]
impl SyncingStore for MemoryBackend {
    async fn sync(&self) -> Result<SyncReport> {
        tokio::time::sleep(self.sync_delay).await;
        self.syncs.fetch_add(1, Ordering::SeqCst);
        Ok(SyncReport::default())
    }
    async fn sync_state(&self) -> SyncState {
        SyncState::default()
    }
    async fn conflicts(&self) -> Vec<SyncConflict> {
        Vec::new()
    }
    async fn recent_activity(&self) -> Vec<SyncEvent> {
        Vec::new()
    }
    async fn held_files(&self) -> Vec<HeldFile> {
        Vec::new()
    }
    async fn resolve(&self, _: &str, _: ConflictChoice) -> Result<()> {
        Ok(())
    }
}

/// A kind handing out one shared memory backend.
struct MemoryKind(Arc<MemoryBackend>, &'static str);

#[async_trait]
impl JournalBackendType for MemoryKind {
    fn kind(&self) -> BackendKind {
        BackendKind::new(self.1)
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
    library_over(MemoryBackend::default(), history)
}

fn library_over(backend: MemoryBackend, history: Option<&std::path::Path>) -> (JournalLibrary, Arc<MemoryBackend>, BackendDescriptor) {
    let backend = Arc::new(backend);
    let mut registry = BackendRegistry::new(Arc::new(InMemorySecretStore::default()));
    registry.register(MemoryKind(backend.clone(), "memory"));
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
    assert_eq!(library.active_descriptor().map(|d| d.id), Some(journal.id));

    let today = library.entry_for_today().await.unwrap();
    assert_eq!(today.text, "# 2026-09-09\n\n");
    // Opening today again finds it rather than making another.
    assert_eq!(library.entry_for_today().await.unwrap().id, today.id);
    assert_eq!(library.summaries().len(), 1);
}

#[tokio::test]
async fn previews_come_from_saves_and_digests() {
    let (library, backend, journal) = library(None);
    backend.days.lock().unwrap().insert(CalendarDate::new(2026, 9, 1), ("# Old day\n\nSee [[2026-09-09]] #trip\n".into(), 1));
    library.activate(journal, true).await.unwrap();

    // The backend lists bare dates; reading fills the preview in.
    assert_eq!(library.summaries()[0].title, None);
    assert_eq!(library.fill_in_missing_previews(8).await, 1);
    let row = library.summaries()[0].clone();
    assert_eq!(row.title.as_deref(), Some("Old day"));
    assert_eq!(row.tags, ["trip"]);
    assert_eq!(library.backlinks(CalendarDate::new(2026, 9, 9)).len(), 1);
    // A second refresh reuses the digest: nothing left to read.
    library.refresh().await.unwrap();
    assert_eq!(library.summaries()[0].title.as_deref(), Some("Old day"));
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
    assert_eq!(library.summaries()[0].title.as_deref(), Some("Second"));

    let versions = library.versions(&today.id);
    assert_eq!(versions.len(), 2);
    assert_eq!(library.text_of_version(&versions[0]).as_deref(), Some("# Second\n"));

    // A stale save is refused, not silently written.
    let stale = library.save("# Third\n", &today.id, metadata.revision.as_ref(), SaveIntent::Commit).await;
    assert!(matches!(stale, Err(JournalStoreError::Conflict { .. })));
}

#[tokio::test]
async fn restores_the_journal_open_last_time() {
    let (library, _, journal) = library(None);
    library.add_journal(journal.clone()).unwrap();
    assert!(library.restore().await.unwrap());
    assert_eq!(library.active_descriptor().map(|d| d.id), Some(journal.id));

    library.rename_journal(journal.id, Some("  Travel ")).unwrap();
    assert_eq!(library.active_descriptor().and_then(|d| d.name).as_deref(), Some("Travel"));
    assert_eq!(library.remove_journal(journal.id).await.unwrap(), None);
    assert!(!library.is_open());
}

#[tokio::test]
async fn saves_go_on_while_a_sync_runs() {
    let slow = MemoryBackend { sync_delay: Duration::from_millis(400), ..MemoryBackend::default() };
    let (library, backend, journal) = library_over(slow, None);
    let library = Arc::new(library);
    library.activate(journal, true).await.unwrap();
    let today = library.entry_for_today().await.unwrap();

    let syncing = tokio::spawn({
        let library = library.clone();
        async move { library.sync().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The sync is still running; the save does not wait for it.
    let saved = tokio::time::timeout(
        Duration::from_millis(100),
        library.save("# Written during sync\n", &today.id, today.metadata.revision.as_ref(), SaveIntent::Commit),
    )
    .await;
    assert!(saved.expect("the save waited for the sync").is_ok());
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 0, "the sync should still be running");
    syncing.await.unwrap().unwrap();
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn overlapping_syncs_are_merged() {
    let slow = MemoryBackend { sync_delay: Duration::from_millis(100), ..MemoryBackend::default() };
    let (library, backend, journal) = library_over(slow, None);
    let library = Arc::new(library);
    library.activate(journal, true).await.unwrap();

    let first = tokio::spawn({
        let library = library.clone();
        async move { library.sync().await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    // Two more asked while the first runs: one more sync covers both.
    let (second, third) = tokio::join!(library.sync(), library.sync());
    first.await.unwrap().unwrap();
    second.unwrap();
    third.unwrap();
    assert_eq!(backend.syncs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_listing_from_a_journal_left_meanwhile_is_dropped() {
    let first = Arc::new(MemoryBackend::default());
    first.days.lock().unwrap().insert(CalendarDate::new(2026, 1, 1), ("# First journal\n".into(), 1));
    let second = Arc::new(MemoryBackend::default());
    second.days.lock().unwrap().insert(CalendarDate::new(2026, 2, 2), ("# Second journal\n".into(), 1));
    let mut registry = BackendRegistry::new(Arc::new(InMemorySecretStore::default()));
    registry.register(MemoryKind(first.clone(), "first"));
    registry.register(MemoryKind(second.clone(), "second"));
    let library = Arc::new(JournalLibrary::new(registry, Arc::new(InMemoryConfigurationStore::new(None)), LibraryOptions::default()));
    library.activate(BackendDescriptor::new(BackendKind::new("first"), BackendSettings::default()), true).await.unwrap();

    // A slow listing of the first journal...
    *first.listing_delay.lock().unwrap() = Duration::from_millis(200);
    let listing = tokio::spawn({
        let library = library.clone();
        async move { library.refresh().await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    // ...outlived by a switch to the second.
    library.activate(BackendDescriptor::new(BackendKind::new("second"), BackendSettings::default()), true).await.unwrap();
    listing.await.unwrap().unwrap();
    let dates: Vec<CalendarDate> = library.summaries().iter().map(|s| s.date).collect();
    assert_eq!(dates, [CalendarDate::new(2026, 2, 2)]);
}
