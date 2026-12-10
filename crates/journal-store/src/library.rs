//! The journal, as the app sees it: one object over "whichever journal is
//! open".
//!
//! [`JournalLibrary`] holds what is the same whatever the backend is: the
//! configured journals and which one is open, opening (activating) one, the
//! summaries the list view draws (kept fresh cheaply with an
//! [`EntryDigestCache`]), the get-or-create that "open today" means, a few
//! past versions of each note, the system search index, and sync.
//!
//! # Concurrency
//!
//! The Swift `JournalLibrary` is an `actor`: calls take turns, but an actor
//! lets the next call in whenever the current one waits (for the disk, for
//! the network). A slow sync therefore never holds up a save. This library
//! works the same way:
//!
//! - Its state sits behind a [`std::sync::Mutex`] that is only ever held for
//!   a moment and **never across an `await`**. A call copies out what it
//!   needs (usually the open backend), does its slow work unlocked, and
//!   locks again to store the outcome.
//! - Every opening of a journal bumps a *generation*. A call that started
//!   on one journal and finishes after the user switched to another sees
//!   the generation moved and drops its outcome instead of mixing the two
//!   journals up -- the Swift library's `guard descriptor?.id == opened`.
//! - Opening, switching, closing and removing journals take turns on a
//!   separate async lock, so two switches never interleave. Reading and
//!   writing entries never take it.
//! - Overlapping syncs are merged: a sync asked for while another runs
//!   waits for it, then runs once more only if nothing started after it
//!   asked (see [`JournalLibrary::sync`]).
//!
//! Two saves of the same entry may still overlap; the backend decides, and
//! both backends here quote revisions, so the later one is refused rather
//! than silently lost.
//!
//! # Not ported
//!
//! The Swift library also moves journals and page folders within a
//! repository, relocates and audits resources, delivers entries between
//! journals, drains a share inbox and parks closed journals until their
//! writes are sent. Those parts are not in this crate yet; see the
//! repository's `PORTING.md`.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::Utc;
use futures::stream::BoxStream;
use futures::StreamExt;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::backend::local_store::{HistoryReason, HistoryVersion, NoteHistory, SyncEvent};
use crate::backend::{
    storage_provider_migration, AttachmentOwner, AttachmentReference, BackendCapabilities, BackendChange, BackendDescriptor,
    BackendKindInfo, BackendRegistry, BackendSettings, ConflictChoice, EntryQuery, HeldFile, JournalBackend, JournalSettings,
    RepositoryManifest, SaveIntent, StorageFolderListing, StorageProvider, SyncConflict, SyncReport, SyncState,
};
use crate::configuration::BackendConfigurationStore;
use crate::search::{EntryIndex, IndexCoordinator, NoEntryIndex, SystemIndexing};
use crate::text::{entry_tags, EntryLink, EntryPreview, TimedEntries};
use crate::{
    CalendarDate, EntryDigest, EntryDigestCache, EntryId, EntryMetadata, EntryRevision, EntrySummary, JournalEntry,
    JournalStoreError, Result,
};

/// Why the last-open journal was not the one opened at launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchFallback {
    /// The journal that could not be reached.
    pub unreachable: Uuid,
    /// The journal opened instead.
    pub opened: Uuid,
    /// What went wrong, for the user.
    pub reason: String,
}

/// How a [`JournalLibrary`] is set up.
pub struct LibraryOptions {
    /// Where past versions of notes are kept on this device (the Swift
    /// package uses Application Support). `None` keeps none.
    pub history_directory: Option<PathBuf>,
    /// The system search index to keep in step.
    pub index: Arc<dyn EntryIndex>,
    /// What "today" is (the Swift package takes a `Calendar`).
    pub today: Arc<dyn Fn() -> CalendarDate + Send + Sync>,
}

impl Default for LibraryOptions {
    fn default() -> Self {
        Self { history_directory: None, index: Arc::new(NoEntryIndex), today: Arc::new(CalendarDate::today) }
    }
}

/// The library's state. Locked only briefly, never across an `await`.
#[derive(Default)]
struct State {
    backend: Option<Arc<dyn JournalBackend>>,
    descriptor: Option<BackendDescriptor>,
    /// Bumped whenever a journal is opened or closed.
    generation: u64,
    opened_capabilities: Option<BackendCapabilities>,
    repository: Option<RepositoryManifest>,
    journals: Vec<BackendDescriptor>,
    providers: Vec<StorageProvider>,
    summaries: Vec<EntrySummary>,
    digests: EntryDigestCache,
    digests_unsaved: bool,
    /// Rows shown with their previous version's preview while re-read.
    stale_rows: BTreeSet<EntryId>,
    history: Option<NoteHistory>,
    launch_fallback: Option<LaunchFallback>,
    sends_in_the_background: bool,
    system_indexing: SystemIndexing,
    change_forwarding: Option<JoinHandle<()>>,
}

/// The open journal, as a call copies it out of the state.
#[derive(Clone)]
struct Opened {
    backend: Arc<dyn JournalBackend>,
    generation: u64,
    journal: Option<Uuid>,
    capabilities: BackendCapabilities,
}

/// Bookkeeping that merges overlapping syncs.
#[derive(Default)]
struct SyncRuns {
    /// How many syncs have started.
    started: u64,
    /// The outcome of the last one, for callers that waited on it.
    last: Option<Result<SyncReport>>,
}

/// The journal, as the app sees it. See the [module documentation](self).
pub struct JournalLibrary {
    registry: BackendRegistry,
    configuration: Arc<dyn BackendConfigurationStore>,
    index: IndexCoordinator<Arc<dyn EntryIndex>>,
    history_directory: Option<PathBuf>,
    today: Arc<dyn Fn() -> CalendarDate + Send + Sync>,
    changes: broadcast::Sender<BackendChange>,
    state: Mutex<State>,
    /// Opening, switching, closing and removing journals take turns here.
    switching: tokio::sync::Mutex<()>,
    /// One sync at a time; see [`JournalLibrary::sync`].
    syncing: tokio::sync::Mutex<()>,
    sync_runs: Mutex<SyncRuns>,
}

impl JournalLibrary {
    /// A library over the kinds in `registry`, remembering its journals in
    /// `configuration`.
    pub fn new(registry: BackendRegistry, configuration: Arc<dyn BackendConfigurationStore>, options: LibraryOptions) -> Self {
        let system_indexing = configuration.load_system_indexing();
        Self {
            registry,
            configuration,
            index: IndexCoordinator::new(options.index),
            history_directory: options.history_directory,
            today: options.today,
            changes: broadcast::channel(64).0,
            state: Mutex::new(State { system_indexing, ..State::default() }),
            switching: tokio::sync::Mutex::new(()),
            syncing: tokio::sync::Mutex::new(()),
            sync_runs: Mutex::new(SyncRuns::default()),
        }
    }

    /// The state, locked. Never hold the guard across an `await`.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The open journal, or `NotOpen`.
    fn opened(&self) -> Result<Opened> {
        let state = self.state();
        let backend = state.backend.clone().ok_or(JournalStoreError::NotOpen)?;
        Ok(Opened {
            capabilities: state.opened_capabilities.unwrap_or_else(|| backend.capabilities()),
            backend,
            generation: state.generation,
            journal: state.descriptor.as_ref().map(|d| d.id),
        })
    }

    // MARK: Reading the state

    /// The open journal.
    pub fn active_descriptor(&self) -> Option<BackendDescriptor> {
        self.state().descriptor.clone()
    }

    /// Every configured journal, in the order they are shown.
    pub fn configured_journals(&self) -> Vec<BackendDescriptor> {
        self.state().journals.clone()
    }

    /// The storage accounts journals are kept in.
    pub fn providers(&self) -> Vec<StorageProvider> {
        self.state().providers.clone()
    }

    /// Whether a journal is open.
    pub fn is_open(&self) -> bool {
        self.state().backend.is_some()
    }

    /// What the open journal can do.
    pub fn capabilities(&self) -> Option<BackendCapabilities> {
        self.opened().ok().map(|o| o.capabilities)
    }

    /// The kinds of storage that can be configured.
    pub fn available_kinds(&self) -> Vec<BackendKindInfo> {
        self.registry.available_kinds()
    }

    /// The open journal's summaries, newest first, as last refreshed.
    pub fn summaries(&self) -> Vec<EntrySummary> {
        self.state().summaries.clone()
    }

    /// The repository manifest the open journal's storage states.
    pub fn repository(&self) -> Option<RepositoryManifest> {
        self.state().repository.clone()
    }

    /// Why launch opened another journal than the last one, if it did.
    pub fn launch_fallback(&self) -> Option<LaunchFallback> {
        self.state().launch_fallback.clone()
    }

    /// Changes made to the open journal elsewhere, for as long as the
    /// library lives (switching journals keeps the stream).
    pub fn changes(&self) -> BoxStream<'static, BackendChange> {
        let receiver = self.changes.subscribe();
        futures::stream::unfold(receiver, |mut receiver| async move {
            match receiver.recv().await {
                Ok(change) => Some((change, receiver)),
                // Fell behind: say "list again" rather than lose changes.
                Err(broadcast::error::RecvError::Lagged(_)) => Some((BackendChange::ListInvalidated, receiver)),
                Err(broadcast::error::RecvError::Closed) => None,
            }
        })
        .boxed()
    }

    // MARK: Storage providers

    /// A journal's full settings: its provider's composed with its own.
    pub fn effective_settings(&self, journal: &BackendDescriptor) -> BackendSettings {
        let providers = self.state().providers.clone();
        if let Some(provider) = journal.provider_id.and_then(|id| providers.iter().find(|p| p.id == id)) {
            if let Ok(composed) = self.registry.composed_settings(provider, journal.path.as_deref().unwrap_or(""), &journal.settings) {
                return composed;
            }
        }
        journal.settings.clone()
    }

    /// The folders at `path` in `provider`, for browsing.
    pub async fn folders(&self, provider: &StorageProvider, path: &str) -> Result<StorageFolderListing> {
        self.registry.folders(provider, path).await
    }

    /// Replaces the list of storage providers.
    pub fn set_providers(&self, providers: Vec<StorageProvider>) -> Result<()> {
        self.configuration.save_providers(&providers)?;
        self.state().providers = providers;
        Ok(())
    }

    fn make_backend(&self, journal: &BackendDescriptor) -> Result<Arc<dyn JournalBackend>> {
        let provider = journal.provider_id.and_then(|id| self.state().providers.iter().find(|p| p.id == id).cloned());
        match provider {
            Some(provider) => {
                self.registry.make_backend_in_provider(&provider, journal.path.as_deref().unwrap_or(""), &journal.settings)
            }
            None => self.registry.make_backend(journal),
        }
    }

    /// Moves journals that carry their account in their own settings onto
    /// storage providers (once; a journal keeps its id).
    fn migrate_to_providers_if_needed(&self, state: &mut State) {
        if !state.journals.iter().any(|j| j.provider_id.is_none()) {
            return;
        }
        let mut keys = HashMap::new();
        for kind in state.journals.iter().map(|j| j.kind.clone()).collect::<BTreeSet<_>>() {
            if let Some((all, identity)) = self.registry.provider_keys(&kind) {
                keys.insert(kind, storage_provider_migration::KindKeys { provider: all, identity });
            }
        }
        if keys.is_empty() {
            return;
        }
        let plan = storage_provider_migration::plan(&state.journals, &state.providers, &keys, |j| j.name.clone());
        if plan.providers == state.providers && plan.journals == state.journals {
            return;
        }
        state.journals = plan.journals;
        state.providers = plan.providers;
        note_failure(self.configuration.save_providers(&state.providers), "could not save the providers");
        note_failure(self.configuration.save_journals(&state.journals), "could not save the journal list");
    }

    // MARK: Opening

    /// Opens the journal that was open last time (or the first configured
    /// one). If it cannot be reached, opens another and says so in
    /// [`launch_fallback`](Self::launch_fallback). Returns whether a
    /// journal is open.
    pub async fn restore(&self) -> Result<bool> {
        let _turn = self.switching.lock().await;
        let saved = self.configuration.load_active_descriptor()?;
        let (chosen, journals) = {
            let mut state = self.state();
            state.journals = self.configuration.load_journals().unwrap_or_default();
            state.providers = self.configuration.load_providers().unwrap_or_default();
            self.migrate_to_providers_if_needed(&mut state);
            let chosen = match &saved {
                Some(saved) if state.journals.iter().any(|j| j.id == saved.id) => {
                    state.journals.iter().find(|j| j.id == saved.id).cloned()
                }
                Some(saved) if state.journals.is_empty() => Some(saved.clone()),
                _ => state.journals.first().cloned(),
            };
            state.launch_fallback = None;
            (chosen, state.journals.clone())
        };
        let Some(chosen) = chosen else { return Ok(false) };
        let is_settled = saved.as_ref() == Some(&chosen) && journals.contains(&chosen);
        match self.activate_now(chosen.clone(), !is_settled).await {
            Ok(()) => Ok(true),
            Err(launch_error) if launch_error.is_transient() => {
                for other in journals.into_iter().filter(|j| j.id != chosen.id) {
                    let opened = other.id;
                    if self.activate_now(other, false).await.is_ok() {
                        self.state().launch_fallback =
                            Some(LaunchFallback { unreachable: chosen.id, opened, reason: launch_error.to_string() });
                        return Ok(true);
                    }
                }
                Err(launch_error)
            }
            Err(error) => Err(error),
        }
    }

    /// Opens `journal`, closing the one open before. The journal's own
    /// settings file (`.journal.json`) wins over what was configured here,
    /// and is written if the journal has none. With `remember`, the journal
    /// is saved as the one to open next launch.
    pub async fn activate(&self, journal: BackendDescriptor, remember: bool) -> Result<()> {
        let _turn = self.switching.lock().await;
        self.activate_now(journal, remember).await
    }

    /// [`activate`](Self::activate), for a caller already holding the
    /// switching turn.
    async fn activate_now(&self, journal: BackendDescriptor, remember: bool) -> Result<()> {
        // Open the new journal first, with nothing locked: entries of the
        // journal open now can still be read and saved meanwhile.
        tracing::info!(journal = %journal.id, kind = %journal.kind, "opening journal");
        let mut candidate = self.make_backend(&journal)?;
        let mut opened = candidate.open().await.inspect_err(|error| {
            tracing::warn!(%error, journal = %journal.id, "could not open journal");
        })?;
        let sends_in_the_background = self.state().sends_in_the_background;
        if let Some(sending) = candidate.as_background_sending() {
            sending.set_sends_in_the_background(sends_in_the_background).await;
        }
        let mut settled = journal.clone();
        if let Some(updated) = &opened.updated_settings {
            settled.settings = journal.settings.merging(updated);
        }
        let schema = self.registry.schema(&settled.kind);
        let stated = match candidate.as_journal_settings_store() {
            Some(store) => Some(store.journal_settings().await),
            None => None,
        };
        match stated {
            Some(Some(stated)) => {
                let merged = stated.applied(&settled, schema.as_ref());
                if merged.settings != settled.settings {
                    // The journal says it is arranged differently: open it
                    // as it says.
                    let rebuilt = self.make_backend(&merged)?;
                    opened = rebuilt.open().await?;
                    candidate.close().await;
                    candidate = rebuilt;
                }
                settled = merged;
                if let Some(updated) = &opened.updated_settings {
                    settled.settings = settled.settings.merging(updated);
                }
            }
            Some(None) => {
                let ours = JournalSettings::describing(&settled, schema.as_ref());
                if !ours.is_default() {
                    if let Some(store) = candidate.as_journal_settings_store() {
                        note_failure(store.write_journal_settings(&ours).await, "could not write the journal's settings file");
                    }
                }
            }
            None => {}
        }
        let repository = match candidate.as_repository_store() {
            Some(store) => store.repository_manifest().await,
            None => None,
        };
        let history = self
            .history_directory
            .as_deref()
            .and_then(|dir| NoteHistory::new(&settled.id.as_hyphenated().to_string().to_uppercase(), dir).ok());
        let digests = self.configuration.load_digests(&settled.id);

        // Swap, in one short critical section.
        let (previous, leaving) = {
            let mut state = self.state();
            let previous = state.backend.replace(candidate.clone());
            let leaving = state.descriptor.as_ref().map(|d| d.id).filter(|id| *id != settled.id);
            if let (Some(id), true) = (leaving, state.digests_unsaved) {
                note_failure(self.configuration.save_digests(&state.digests, &id), "could not save the preview cache");
            }
            if let Some(task) = state.change_forwarding.take() {
                task.abort();
            }
            state.generation += 1;
            state.descriptor = Some(settled.clone());
            state.opened_capabilities = opened.capabilities;
            state.repository = repository;
            state.summaries.clear();
            state.stale_rows.clear();
            state.digests = digests;
            state.digests_unsaved = false;
            state.history = history;
            record(&mut state.journals, &settled);
            if remember {
                self.configuration.save_active_descriptor(Some(&settled))?;
                self.configuration.save_journals(&state.journals)?;
            }
            self.start_forwarding_changes(&mut state, &candidate);
            (previous, leaving)
        };

        // Leave the previous journal. Closing sends what it holds (the
        // Swift library parks it until its writes are out).
        if let Some(previous) = previous {
            previous.close().await;
        }
        if leaving.is_some() && self.state().system_indexing.indexes_anything() {
            note_failure(self.index.purge().await, "could not clear the search index");
        }
        self.refresh().await?;
        Ok(())
    }

    fn start_forwarding_changes(&self, state: &mut State, backend: &Arc<dyn JournalBackend>) {
        let declared = state.opened_capabilities.unwrap_or_else(|| backend.capabilities());
        if !declared.emits_change_notifications {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let backend = backend.clone();
        let sender = self.changes.clone();
        state.change_forwarding = Some(runtime.spawn(async move {
            let mut changes = backend.changes().await;
            while let Some(change) = changes.next().await {
                let _ = sender.send(change);
            }
        }));
    }

    /// Opens `candidate` on its own, lists it and closes it: how many
    /// entries it holds. For checking settings before saving them.
    pub async fn test(&self, candidate: &BackendDescriptor) -> Result<usize> {
        let trial = self.make_backend(candidate)?;
        let result = async {
            trial.open().await?;
            Ok(trial.summaries().await?.len())
        }
        .await;
        trial.close().await;
        result
    }

    /// Closes the open journal; nothing is open afterwards.
    pub async fn deactivate(&self) -> Result<()> {
        let _turn = self.switching.lock().await;
        self.deactivate_now().await
    }

    async fn deactivate_now(&self) -> Result<()> {
        let previous = {
            let mut state = self.state();
            if let Some(task) = state.change_forwarding.take() {
                task.abort();
            }
            if let (Some(id), true) = (state.descriptor.as_ref().map(|d| d.id), state.digests_unsaved) {
                note_failure(self.configuration.save_digests(&state.digests, &id), "could not save the preview cache");
            }
            state.generation += 1;
            state.descriptor = None;
            state.opened_capabilities = None;
            state.repository = None;
            state.summaries.clear();
            state.digests = EntryDigestCache::default();
            state.digests_unsaved = false;
            state.history = None;
            state.backend.take()
        };
        if let Some(previous) = previous {
            previous.close().await;
        }
        self.configuration.save_active_descriptor(None)
    }

    // MARK: Configured journals

    /// Adds (or replaces) a configured journal without opening it.
    pub fn add_journal(&self, journal: BackendDescriptor) -> Result<()> {
        let mut state = self.state();
        record(&mut state.journals, &journal);
        self.configuration.save_journals(&state.journals)
    }

    /// Renames a journal (`None` or blank: back to its default name).
    pub fn rename_journal(&self, id: Uuid, name: Option<&str>) -> Result<()> {
        let name = name.map(str::trim).filter(|n| !n.is_empty()).map(str::to_owned);
        self.update_look(id, |journal| journal.name = name.clone())
    }

    /// Turns pages on or off for a journal.
    pub fn set_pages(&self, keeps: bool, id: Uuid) -> Result<()> {
        self.update_look(id, |journal| journal.pages_enabled = Some(keeps))
    }

    /// Sets a journal's icon and colour.
    pub fn set_appearance(&self, symbol: Option<String>, tint: Option<String>, id: Uuid) -> Result<()> {
        self.update_look(id, |journal| {
            journal.symbol = symbol.clone();
            journal.tint = tint.clone();
        })
    }

    fn update_look(&self, id: Uuid, change: impl Fn(&mut BackendDescriptor)) -> Result<()> {
        let mut state = self.state();
        let Some(index) = state.journals.iter().position(|j| j.id == id) else { return Ok(()) };
        let before = state.journals[index].clone();
        change(&mut state.journals[index]);
        if state.journals[index] == before {
            return Ok(());
        }
        self.configuration.save_journals(&state.journals)?;
        if let Some(descriptor) = state.descriptor.as_mut().filter(|d| d.id == id) {
            change(descriptor);
            let saved = descriptor.clone();
            self.configuration.save_active_descriptor(Some(&saved))?;
        }
        Ok(())
    }

    /// Replaces a journal's configuration, reopening it if it is open.
    pub async fn update_journal(&self, journal: BackendDescriptor) -> Result<()> {
        let _turn = self.switching.lock().await;
        let open = self.opened().ok().filter(|o| o.journal == Some(journal.id));
        if let Some(open) = open {
            if let Some(store) = open.backend.as_journal_settings_store() {
                let ours = JournalSettings::describing(&journal, self.registry.schema(&journal.kind).as_ref());
                note_failure(store.write_journal_settings(&ours).await, "could not write the journal's settings file");
            }
            return self.activate_now(journal, true).await;
        }
        let mut state = self.state();
        record(&mut state.journals, &journal);
        self.configuration.save_journals(&state.journals)
    }

    /// Opens the configured journal `id`.
    pub async fn switch_to_journal(&self, id: Uuid) -> Result<()> {
        let _turn = self.switching.lock().await;
        let (target, is_open) = {
            let state = self.state();
            let target = state.journals.iter().find(|j| j.id == id).cloned();
            (target, state.descriptor.as_ref().map(|d| d.id) == Some(id))
        };
        let target = target.ok_or_else(|| JournalStoreError::invalid("journal", "is no longer one of the configured journals"))?;
        if is_open {
            return Ok(());
        }
        self.activate_now(target, true).await
    }

    /// Forgets a journal (its files stay where they are). If it was open,
    /// opens the next one; returns the journal open afterwards.
    pub async fn remove_journal(&self, id: Uuid) -> Result<Option<BackendDescriptor>> {
        let _turn = self.switching.lock().await;
        let (was_open, next) = {
            let mut state = self.state();
            if !state.journals.iter().any(|j| j.id == id) {
                return Ok(state.descriptor.clone());
            }
            state.journals.retain(|j| j.id != id);
            self.configuration.save_journals(&state.journals)?;
            (state.descriptor.as_ref().map(|d| d.id) == Some(id), state.journals.first().cloned())
        };
        note_failure(self.configuration.save_digests(&EntryDigestCache::default(), &id), "could not save the preview cache");
        if !was_open {
            return Ok(self.active_descriptor());
        }
        match next {
            Some(next) => {
                self.activate_now(next, true).await?;
                Ok(self.active_descriptor())
            }
            None => {
                self.deactivate_now().await?;
                Ok(None)
            }
        }
    }

    // MARK: Entries

    /// Lists the open journal again, reusing what the digest cache knows,
    /// and returns the summaries newest first.
    pub async fn refresh(&self) -> Result<Vec<EntrySummary>> {
        let open = self.opened()?;
        let known = self.state().digests.clone();
        let listed = open.backend.summaries_reusing(&known).await?;

        let mut state = self.state();
        if state.generation != open.generation {
            // Another journal was opened meanwhile; this listing is not
            // its.
            return Ok(state.summaries.clone());
        }
        let state = &mut *state;
        let before = state.digests.clone();
        // A backend that parsed timed entries while listing: keep its reading.
        for summary in listed.iter().filter(|s| s.timed_entries.is_some()) {
            let Some(revision) = summary.metadata.revision.clone() else { continue };
            if state.digests.get(&summary.id).is_some_and(|d| d.is_current(Some(&revision))) {
                continue;
            }
            let digest = EntryDigest {
                revision: Some(revision),
                title: summary.title.clone(),
                excerpt: summary.excerpt.clone(),
                tags: summary.tags.clone(),
                linked_dates: summary.linked_dates.clone(),
                timed_entries: summary.timed_entries.clone(),
                reading_version: Some(EntryDigest::CURRENT_READING_VERSION),
            };
            state.digests.set(&summary.id, Some(digest));
        }
        let shown: HashMap<EntryId, EntrySummary> = state.summaries.iter().map(|s| (s.id.clone(), s.clone())).collect();
        let mut sorted = listed;
        sorted.sort_by_key(|s| std::cmp::Reverse(s.date));
        let mut summaries = Vec::with_capacity(sorted.len());
        for summary in sorted {
            if let Some(digest) = state.digests.get(&summary.id).filter(|d| d.is_current(summary.metadata.revision.as_ref())) {
                state.stale_rows.remove(&summary.id);
                summaries.push(digest.applied(&summary));
                continue;
            }
            // Changed since it was read: show the last version's preview
            // until it is read again, rather than a bare date.
            if let Some(before) = shown.get(&summary.id).filter(|b| {
                summary.title.is_none() && summary.timed_entries.is_none() && (b.title.is_some() || b.timed_entries.is_some())
            }) {
                state.stale_rows.insert(summary.id.clone());
                summaries.push(EntrySummary {
                    title: before.title.clone(),
                    excerpt: before.excerpt.clone(),
                    tags: before.tags.clone(),
                    linked_dates: before.linked_dates.clone(),
                    timed_entries: before.timed_entries.clone(),
                    ..summary
                });
                continue;
            }
            state.stale_rows.remove(&summary.id);
            summaries.push(summary);
        }
        state.summaries = summaries;
        if let Some(id) = open.journal {
            let ids: Vec<EntryId> = state.summaries.iter().map(|s| s.id.clone()).collect();
            state.digests.prune(ids.iter());
            if state.digests_unsaved || state.digests != before {
                note_failure(self.configuration.save_digests(&state.digests, &id), "could not save the preview cache");
                state.digests_unsaved = false;
            }
        }
        Ok(state.summaries.clone())
    }

    /// Reads up to `limit` entries the list shows without a preview, and
    /// fills their previews in. Returns how many were filled.
    pub async fn fill_in_missing_previews(&self, limit: usize) -> usize {
        let Ok(open) = self.opened() else { return 0 };
        let pending: Vec<EntrySummary> = {
            let state = self.state();
            state
                .summaries
                .iter()
                .filter(|s| state.digests.needs_reading(s) || state.stale_rows.contains(&s.id))
                .take(limit)
                .cloned()
                .collect()
        };
        if pending.is_empty() {
            return 0;
        }
        let read = futures::future::join_all(pending.iter().map(|summary| {
            let backend = open.backend.clone();
            async move {
                let entry = backend.entry_on(summary.date).await.ok().flatten();
                let revision = entry.as_ref().and_then(|e| e.metadata.revision.clone()).or_else(|| summary.metadata.revision.clone());
                (summary.id.clone(), revision, entry.map(|e| e.text))
            }
        }))
        .await;

        let mut state = self.state();
        if state.generation != open.generation {
            return 0;
        }
        let state = &mut *state;
        let mut filled = 0;
        for (id, revision, text) in read {
            let Some(text) = text else {
                state.digests.set(&id, Some(EntryDigest::unreadable(revision)));
                continue;
            };
            let digest = EntryDigest::from_text(&text, revision);
            state.digests.set(&id, Some(digest.clone()));
            let was_stale = state.stale_rows.remove(&id);
            if let Some(row) = state.summaries.iter_mut().find(|s| s.id == id) {
                *row = if was_stale {
                    digest.applied(&EntrySummary::new(row.id.clone(), row.date).with_metadata(row.metadata.clone()))
                } else {
                    digest.applied(row)
                };
                filled += 1;
            }
        }
        if let Some(id) = open.journal {
            note_failure(self.configuration.save_digests(&state.digests, &id), "could not save the preview cache");
        }
        filled
    }

    /// An entry by id.
    pub async fn entry(&self, id: &EntryId) -> Result<JournalEntry> {
        self.opened()?.backend.entry(id).await
    }

    /// The entry for a day, if there is one.
    pub async fn entry_on(&self, date: CalendarDate) -> Result<Option<JournalEntry>> {
        self.opened()?.backend.entry_on(date).await
    }

    /// Today's entry, created if there is none yet.
    pub async fn entry_for_today(&self) -> Result<JournalEntry> {
        self.entry_starting_if_needed((self.today)(), None).await
    }

    /// The entry for `date`, created with `text` (or a heading naming the
    /// day) if there is none.
    pub async fn entry_starting_if_needed(&self, date: CalendarDate, text: Option<&str>) -> Result<JournalEntry> {
        let backend = self.opened()?.backend;
        if let Some(existing) = backend.entry_on(date).await? {
            return Ok(existing);
        }
        let starter = Self::starter_text(date);
        let created = match backend.create(date, text.unwrap_or(&starter)).await {
            Ok(created) => created,
            // Made by an overlapping call a moment ago: that one is it.
            Err(JournalStoreError::EntryAlreadyExists(_)) => {
                return backend.entry_on(date).await?.ok_or(JournalStoreError::EntryAlreadyExists(date));
            }
            Err(error) => return Err(error),
        };
        note_failure(self.refresh().await, "could not refresh the entry list");
        Ok(created)
    }

    /// The text a new day starts with.
    pub fn starter_text(date: CalendarDate) -> String {
        format!("# {}\n\n", date.iso8601())
    }

    /// Saves an entry's text, quoting the revision it was based on. A
    /// committing save also keeps a version in the note's history and
    /// updates the system index.
    pub async fn save(&self, text: &str, id: &EntryId, expecting: Option<&EntryRevision>, intent: SaveIntent) -> Result<EntryMetadata> {
        let open = self.opened()?;
        let metadata = open.backend.write(text, id, expecting, intent).await?;
        let (history, indexing, summary) = {
            let mut state = self.state();
            if state.generation != open.generation {
                return Ok(metadata);
            }
            update_cached_summary(&mut state, id, text, &metadata);
            let summary = state.summaries.iter().find(|s| &s.id == id).cloned();
            (state.history.clone(), state.system_indexing, summary)
        };
        if intent == SaveIntent::Commit {
            if let Some(history) = history {
                history.record(text, &history_key(id), HistoryReason::Saved, Utc::now());
            }
            if let (true, Some(summary)) = (indexing.indexes_anything(), summary) {
                note_failure(self.index.update(&summary, Some(text), indexing).await, "could not update the search index");
            }
        }
        Ok(metadata)
    }

    /// Deletes an entry.
    pub async fn delete(&self, id: &EntryId) -> Result<()> {
        let open = self.opened()?;
        open.backend.delete(id).await?;
        let date = {
            let mut state = self.state();
            if state.generation != open.generation {
                return Ok(());
            }
            let date = state.summaries.iter().find(|s| &s.id == id).map(|s| s.date);
            state.summaries.retain(|s| &s.id != id);
            date
        };
        if let Some(date) = date {
            note_failure(self.index.remove(date).await, "could not remove from the search index");
        }
        Ok(())
    }

    /// Sends anything held back by draft saves.
    pub async fn flush(&self) -> Result<()> {
        self.opened()?.backend.flush().await
    }

    /// Entries matching `query`, newest first: from the system index when
    /// it is on, else from the backend if it searches remotely, else from
    /// the summaries in memory.
    pub async fn search(&self, query: &EntryQuery) -> Result<Vec<EntrySummary>> {
        let open = self.opened()?;
        let indexing = self.state().system_indexing;
        let text = query.text.trim();
        let newest_first = |mut found: Vec<EntrySummary>| {
            found.sort_by_key(|s| std::cmp::Reverse(s.date));
            found
        };
        if !text.is_empty() && indexing.indexes_anything() {
            if let Ok(Some(dates)) = self.index.search(text, indexing).await {
                let matched: BTreeSet<CalendarDate> = dates.into_iter().collect();
                let summaries = self.summaries();
                let found: Vec<EntrySummary> = summaries.iter().filter(|s| matched.contains(&s.date)).cloned().collect();
                let mut union = query.narrowed(found);
                let already: BTreeSet<EntryId> = union.iter().map(|s| s.id.clone()).collect();
                union.extend(summaries.into_iter().filter(|s| query.matches(s) && !already.contains(&s.id)));
                if !union.is_empty() {
                    return Ok(newest_first(union));
                }
            }
        }
        if !open.capabilities.searches_remotely {
            return Ok(newest_first(self.summaries().into_iter().filter(|s| query.matches(s)).collect()));
        }
        Ok(newest_first(open.backend.search(query).await?))
    }

    /// The entries that link to `date`.
    pub fn backlinks(&self, date: CalendarDate) -> Vec<EntrySummary> {
        let state = self.state();
        state.summaries.iter().filter(|s| s.date != date && s.linked_dates.contains(&date)).cloned().collect()
    }

    // MARK: Attachments

    /// Stores a picture or file for a day's entry.
    pub async fn store_attachment(&self, data: &[u8], preferred_name: &str, date: CalendarDate) -> Result<AttachmentReference> {
        let backend = self.attachment_backend()?;
        let store = backend.as_attachment_store().ok_or_else(|| JournalStoreError::Unsupported("storing pictures".to_owned()))?;
        store.store(data, preferred_name, date).await
    }

    /// Stores a picture or file for a day or a page.
    pub async fn store_attachment_for(&self, data: &[u8], preferred_name: &str, owner: &AttachmentOwner) -> Result<AttachmentReference> {
        let backend = self.attachment_backend()?;
        let store = backend.as_attachment_store().ok_or_else(|| JournalStoreError::Unsupported("storing pictures".to_owned()))?;
        store.store_for(data, preferred_name, owner).await
    }

    /// The bytes of a stored file.
    pub async fn attachment(&self, markdown_path: &str) -> Result<Option<Vec<u8>>> {
        let backend = self.opened()?.backend;
        match backend.as_attachment_store() {
            Some(store) => store.attachment(markdown_path).await,
            None => Ok(None),
        }
    }

    fn attachment_backend(&self) -> Result<Arc<dyn JournalBackend>> {
        let open = self.opened()?;
        if !open.capabilities.stores_attachments || open.backend.as_attachment_store().is_none() {
            return Err(JournalStoreError::Unsupported("storing pictures".to_owned()));
        }
        Ok(open.backend)
    }

    // MARK: Sync

    /// Whether the open journal keeps a copy on this device and syncs it.
    pub fn keeps_a_local_copy(&self) -> bool {
        self.opened().is_ok_and(|o| o.backend.as_syncing_store().is_some())
    }

    /// Whether the open journal is shown from its copy (server away).
    pub async fn is_serving_from_a_copy(&self) -> bool {
        let Ok(open) = self.opened() else { return false };
        match open.backend.as_offline_aware() {
            Some(store) => store.is_serving_from_a_copy().await,
            None => false,
        }
    }

    /// Syncs the open journal, then takes up any name, icon or colour
    /// another device gave it (and states ours where the journal has none).
    ///
    /// Saves and reads go on while it runs. A sync asked for while another
    /// is running waits for that one; if that one started *after* this
    /// call, it already covers it and its report is returned, else one more
    /// sync runs.
    pub async fn sync(&self) -> Result<SyncReport> {
        let asked_at = self.sync_runs.lock().unwrap_or_else(|p| p.into_inner()).started;
        let _turn = self.syncing.lock().await;
        {
            let mut runs = self.sync_runs.lock().unwrap_or_else(|p| p.into_inner());
            if runs.started > asked_at {
                if let Some(last) = runs.last.clone() {
                    tracing::debug!("sync merged into one that started after it was asked for");
                    return last;
                }
            }
            runs.started += 1;
        }
        let outcome = self.sync_once().await;
        self.sync_runs.lock().unwrap_or_else(|p| p.into_inner()).last = Some(outcome.clone());
        outcome
    }

    async fn sync_once(&self) -> Result<SyncReport> {
        let open = self.opened()?;
        let report = match open.backend.as_syncing_store() {
            Some(store) => store.sync().await?,
            None => SyncReport::default(),
        };
        if let (Some(id), Some(store)) = (open.journal, open.backend.as_journal_settings_store()) {
            let stated = store.journal_settings().await;
            if let Some(written) = self.reconcile_look(id, stated) {
                note_failure(store.write_journal_settings(&written).await, "could not write the journal's settings file");
            }
        }
        if open.backend.as_syncing_store().is_none() || report.fetched > 0 || report.sent > 0 {
            if let Some(store) = open.backend.as_repository_store() {
                if let Some(read) = store.repository_manifest().await {
                    let mut state = self.state();
                    if state.generation == open.generation {
                        state.repository = Some(read);
                    }
                }
            }
        }
        Ok(report)
    }

    /// Adopts the look the journal states; returns the settings to write
    /// back when the journal's file is missing something this device knows.
    fn reconcile_look(&self, id: Uuid, stated: Option<JournalSettings>) -> Option<JournalSettings> {
        let mut state = self.state();
        let index = state.journals.iter().position(|j| j.id == id)?;
        if let Some(stated) = &stated {
            let current = state.journals[index].clone();
            let mut adopted = current.clone();
            if let Some(name) = stated.name.as_ref().filter(|n| !n.trim().is_empty()) {
                adopted.name = Some(name.clone());
            }
            if let Some(pages) = stated.pages_enabled {
                adopted.pages_enabled = Some(pages);
            }
            if let Some(symbol) = stated.symbol.as_ref().filter(|s| !s.is_empty()) {
                adopted.symbol = Some(symbol.clone());
            }
            if let Some(tint) = stated.tint.as_ref().filter(|t| !t.is_empty()) {
                adopted.tint = Some(tint.clone());
            }
            if adopted != current {
                state.journals[index] = adopted.clone();
                note_failure(self.configuration.save_journals(&state.journals), "could not save the journal list");
                if state.descriptor.as_ref().map(|d| d.id) == Some(id) {
                    state.descriptor = Some(adopted.clone());
                    note_failure(self.configuration.save_active_descriptor(Some(&adopted)), "could not remember the open journal");
                }
            }
        }
        let adopted = &state.journals[index];
        let ours = JournalSettings::describing(adopted, self.registry.schema(&adopted.kind).as_ref());
        let missing = match &stated {
            Some(stated) => {
                (stated.name.is_none() && ours.name.is_some())
                    || (stated.pages_enabled.is_none() && ours.pages_enabled.is_some())
                    || (stated.symbol.is_none() && ours.symbol.is_some())
                    || (stated.tint.is_none() && ours.tint.is_some())
            }
            None => !ours.is_default(),
        };
        if !missing {
            return None;
        }
        let mut written = stated.unwrap_or_default();
        written.name = written.name.or(ours.name);
        written.pages_enabled = written.pages_enabled.or(ours.pages_enabled);
        written.symbol = written.symbol.or(ours.symbol);
        written.tint = written.tint.or(ours.tint);
        for (key, value) in ours.fields {
            written.fields.entry(key).or_insert(value);
        }
        Some(written)
    }

    /// The open backend, if it syncs.
    fn syncing_backend(&self) -> Option<Arc<dyn JournalBackend>> {
        self.opened().ok().map(|o| o.backend).filter(|b| b.as_syncing_store().is_some())
    }

    /// Where sync stands.
    pub async fn sync_state(&self) -> SyncState {
        match self.syncing_backend() {
            Some(backend) => backend.as_syncing_store().expect("checked").sync_state().await,
            None => SyncState::default(),
        }
    }

    /// What sync did lately.
    pub async fn recent_sync_activity(&self) -> Vec<SyncEvent> {
        match self.syncing_backend() {
            Some(backend) => backend.as_syncing_store().expect("checked").recent_activity().await,
            None => Vec::new(),
        }
    }

    /// The files the copy holds.
    pub async fn held_files(&self) -> Vec<HeldFile> {
        match self.syncing_backend() {
            Some(backend) => backend.as_syncing_store().expect("checked").held_files().await,
            None => Vec::new(),
        }
    }

    /// The clashes waiting for the user.
    pub async fn sync_conflicts(&self) -> Vec<SyncConflict> {
        match self.syncing_backend() {
            Some(backend) => backend.as_syncing_store().expect("checked").conflicts().await,
            None => Vec::new(),
        }
    }

    /// Settles a clash, keeping both sides in the note's history first so
    /// the choice can be undone.
    pub async fn resolve_conflict(&self, path: &str, choice: ConflictChoice) -> Result<()> {
        let Some(backend) = self.syncing_backend() else { return Ok(()) };
        let store = backend.as_syncing_store().expect("checked");
        let history = self.state().history.clone();
        if let Some(history) = history {
            if let Some(clash) = store.conflicts().await.into_iter().find(|c| c.path == path) {
                let key = history_key_for_path(path);
                for side in [clash.mine, clash.theirs].into_iter().flatten() {
                    history.record(&side, &key, HistoryReason::SettledAClash, Utc::now());
                }
            }
        }
        store.resolve(path, choice).await?;
        note_failure(self.refresh().await, "could not refresh the entry list");
        Ok(())
    }

    /// Whether writing is sent by a task behind the editor, for every
    /// journal opened from now on and the one open now.
    pub async fn set_sends_in_the_background(&self, on: bool) {
        let backend = {
            let mut state = self.state();
            state.sends_in_the_background = on;
            state.backend.clone()
        };
        if let Some(sending) = backend.as_ref().and_then(|b| b.as_background_sending()) {
            sending.set_sends_in_the_background(on).await;
        }
    }

    // MARK: History

    /// The kept versions of an entry, newest first.
    pub fn versions(&self, id: &EntryId) -> Vec<HistoryVersion> {
        let history = self.state().history.clone();
        history.map(|h| h.versions(&history_key(id))).unwrap_or_default()
    }

    /// The text of a kept version.
    pub fn text_of_version(&self, version: &HistoryVersion) -> Option<String> {
        let history = self.state().history.clone();
        history.and_then(|h| h.text(version))
    }

    /// Keeps `text` as a version of an entry (before replacing it, say).
    pub fn keep_version(&self, text: &str, id: &EntryId) {
        let history = self.state().history.clone();
        if let Some(history) = history {
            history.record(text, &history_key(id), HistoryReason::SettledAClash, Utc::now());
        }
    }

    /// The bytes the history takes on this device.
    pub fn history_byte_count(&self) -> u64 {
        let history = self.state().history.clone();
        history.as_ref().map_or(0, NoteHistory::byte_count)
    }

    /// Forgets every kept version.
    pub fn clear_history(&self) -> Result<()> {
        let history = self.state().history.clone();
        history.map_or(Ok(()), |h| h.remove_all())
    }

    // MARK: System index

    /// How much the system search index is given.
    pub fn system_indexing(&self) -> SystemIndexing {
        self.state().system_indexing
    }

    /// Changes how much the system index is given, and brings the index in
    /// line (purging what it may no longer hold).
    pub async fn set_system_indexing(&self, setting: SystemIndexing) -> Result<()> {
        let previous = std::mem::replace(&mut self.state().system_indexing, setting);
        self.configuration.save_system_indexing(setting)?;
        self.reindex(setting, previous).await.map(|_| ())
    }

    /// Indexes every entry again. Returns how many were indexed.
    pub async fn refresh_system_index(&self) -> Result<usize> {
        let setting = self.system_indexing();
        self.reindex(setting, setting).await
    }

    async fn reindex(&self, setting: SystemIndexing, previous: SystemIndexing) -> Result<usize> {
        let backend = self.opened().ok().map(|o| o.backend);
        let summaries = self.summaries();
        self.index
            .reconcile(setting, previous, &summaries, |date| {
                let backend = backend.clone();
                async move {
                    match backend {
                        Some(backend) => Ok(backend.entry_on(date).await?.map(|e| e.text)),
                        None => Ok(None),
                    }
                }
            })
            .await
    }
}

impl Drop for JournalLibrary {
    fn drop(&mut self) {
        if let Some(task) = self.state().change_forwarding.take() {
            task.abort();
        }
    }
}

/// Adds `journal` to `journals`, or replaces the one with its id.
fn record(journals: &mut Vec<BackendDescriptor>, journal: &BackendDescriptor) {
    match journals.iter_mut().find(|j| j.id == journal.id) {
        Some(existing) => *existing = journal.clone(),
        None => journals.push(journal.clone()),
    }
}

/// Updates a row after a save, from the saved text.
fn update_cached_summary(state: &mut State, id: &EntryId, text: &str, metadata: &EntryMetadata) {
    let digest = EntryDigest::from_text(text, metadata.revision.clone());
    if let Some(row) = state.summaries.iter_mut().find(|s| &s.id == id) {
        let preview = EntryPreview::extract(text);
        row.title = preview.title;
        row.excerpt = preview.excerpt;
        row.tags = entry_tags::extract(text);
        row.linked_dates = EntryLink::dates(text);
        row.timed_entries = Some(TimedEntries::parse(text));
        row.metadata = metadata.clone();
    }
    state.digests.set(id, Some(digest));
    state.digests_unsaved = true;
}

/// The key an entry's history is kept under.
fn history_key(id: &EntryId) -> String {
    id.0.clone()
}

/// The key a synced file's history is kept under: its path without the
/// Markdown extension (so a day's path and its id agree).
fn history_key_for_path(path: &str) -> String {
    for suffix in [".md", ".markdown", ".txt"] {
        if let Some(stem) = path.strip_suffix(suffix) {
            return stem.to_owned();
        }
    }
    path.to_owned()
}

/// Logs a failure the library carries on without: a cache or index not
/// updated, a settings file not written. The Swift version drops these with
/// `try?`; here they at least reach the app's `tracing` subscriber.
fn note_failure<T, E: std::fmt::Display>(result: std::result::Result<T, E>, what: &str) {
    if let Err(error) = result {
        tracing::warn!(%error, "{what}");
    }
}
