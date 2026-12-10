//! The WebDAV backend: entries as Markdown files in a server folder, with a
//! copy on this device so the journal opens, reads and takes writes while
//! the server cannot be reached.
//!
//! # How writes travel
//!
//! Every write is first *held*: kept in memory and in the on-disk outbox
//! ([`PendingWrites`]), so it survives the app quitting. A committing write
//! is then sent at once (or, with background sending on, by a task behind
//! the editor); a draft write waits for [`JournalBackend::flush`] or
//! [`SyncingStore::sync`]. Each send quotes the ETag the write was based on
//! (`If-Match`), so a change made on another device is never overwritten:
//! the server answers 412, and the clash is kept in [`PendingConflicts`]
//! until the user decides -- unless the two versions can be merged without
//! asking (see [`crate::sync`]).
//!
//! # The copy
//!
//! Everything read is kept in a [`LocalMirror`]. Once the mirror holds the
//! journal, `open` succeeds without the network and reads are served from it
//! whenever its revision matches the server's latest listing.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use journal_store::backend::local_store::{LocalMirror, PendingConflicts, PendingDeletions, PendingWrites, SyncDirection, SyncEvent, SyncLog};
use journal_store::backend::{
    AttachmentLocation, AttachmentStore, BackendCapabilities, BackendChange, BackendSettings, EntryLayout, FlatDatedLayout,
    ForeignFileStore, JournalArrangement, JournalSettingsStore, OfflineAwareStore, OpenResult, PageStore, RepositoryStore,
    SaveIntent, SecretRef, SettingValue, SyncingStore, BackgroundSending,
};
use journal_store::configuration::SecretStore;
use journal_store::text::util::percent_decode_or_keep;
use journal_store::{
    CalendarDate, EntryId, EntryMetadata, EntryRevision, EntrySummary, JournalBackend, JournalEntry, JournalStoreError,
    PublishState, Result,
};
use futures::future::{BoxFuture, Shared};
use url::Url;

use crate::client::WebDavClient;
use crate::multistatus::DavResource;

/// How a [`WebDavBackend`] reaches its server and where it keeps its copy.
#[derive(Clone, Debug)]
pub struct WebDavOptions {
    /// The journal's folder on the server.
    pub root: Url,
    /// The account to sign in as.
    pub username: String,
    /// Where the password is kept in the [`SecretStore`].
    pub password: SecretRef,
    /// Whether plain `http://` is allowed. Basic authentication sends the
    /// password with every request, so it is refused unless this is on.
    pub allows_insecure_transport: bool,
    /// Where resources go, and how the journal's folders are arranged.
    pub attachments: AttachmentLocation,
    /// The folder on this device to keep the offline copy, the outbox and
    /// the sync log in (the Swift package uses Application Support). Each
    /// journal gets its own subfolder. `None` keeps nothing on disk: the
    /// journal then needs the server to open, and unsent writes are lost
    /// when the backend goes away.
    pub local_directory: Option<PathBuf>,
}

impl WebDavOptions {
    /// Options for the folder at `root`, signing in as `username`, with the
    /// default arrangement and no copy on disk.
    pub fn new(root: Url, username: impl Into<String>, password: SecretRef) -> Self {
        Self {
            root,
            username: username.into(),
            password,
            allows_insecure_transport: false,
            attachments: AttachmentLocation::default(),
            local_directory: None,
        }
    }
}

/// A journal kept in a folder on a WebDAV server (Nextcloud, ownCloud, or
/// any other), with a copy on this device.
///
/// Cheap to clone: clones share one journal.
#[derive(Clone)]
pub struct WebDavBackend {
    pub(crate) inner: Arc<Inner>,
}

/// What every clone of a backend shares.
pub(crate) struct Inner {
    /// The journal's folder, always ending in `/`.
    pub root: Url,
    username: String,
    password: SecretRef,
    secrets: Arc<dyn SecretStore>,
    allows_insecure_transport: bool,
    pub layout: FlatDatedLayout,
    /// Writes not yet on the server, kept on disk.
    pub outbox: Option<PendingWrites>,
    /// The copy of the journal.
    pub mirror: Option<LocalMirror>,
    /// Deletions not yet on the server.
    pub tombstones: Option<PendingDeletions>,
    /// Clashes waiting for the user.
    pub clashes: Option<PendingConflicts>,
    /// What sync did lately.
    pub log: Option<SyncLog>,
    state: Mutex<State>,
    /// One lock per path, so two sends of one file never overlap.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

/// The backend's changing state. Never held across an `await`.
#[derive(Default)]
pub(crate) struct State {
    /// The connection, while the server is reachable.
    pub client: Option<WebDavClient>,
    /// Whether the last attempt to reach the server failed.
    pub last_attempt_failed: bool,
    /// Where resources go (may be corrected on opening).
    pub attachments: AttachmentLocation,
    /// Writes held until sent, by journal path.
    pub pending: HashMap<String, Vec<u8>>,
    /// The latest ETag seen for each path.
    pub revisions: HashMap<String, String>,
    /// Whether committing writes are sent by a task behind the editor.
    pub sends_in_the_background: bool,
    /// That task, while it runs; shared, so anyone can wait for it.
    pub sender: Option<Shared<BoxFuture<'static, ()>>>,
    /// Whether more was held while the task was sending.
    pub send_again: bool,
    /// The revision each held write was based on, for background sends.
    pub quoted_for_sending: HashMap<String, EntryRevision>,
    /// For each path, the ETags this backend's own writes replaced, mapped
    /// to the ETag they produced -- so a revision the editor still holds
    /// from before its own last save is recognised.
    pub own_writes: HashMap<String, HashMap<String, String>>,
}

/// Why creating a file failed.
pub(crate) enum CreateFailure {
    /// A file is already there (or held to be sent).
    AlreadyThere,
    /// Anything else.
    Failed(JournalStoreError),
}

impl From<JournalStoreError> for CreateFailure {
    fn from(error: JournalStoreError) -> Self {
        Self::Failed(error)
    }
}

impl WebDavBackend {
    /// The registered name of the kind.
    pub const KIND: &'static str = "webdav";

    /// A backend for the server folder in `options`, reading the password
    /// from `secrets` when it connects.
    pub fn new(options: WebDavOptions, secrets: Arc<dyn SecretStore>) -> Self {
        let root = with_trailing_slash(options.root);
        let arrangement = &options.attachments.arrangement;
        let mut identity = format!("{}|{}", root.as_str(), options.username);
        if arrangement.is_pages_collection {
            identity += &format!("|pages:{}", arrangement.pages_folder.join("/"));
        } else if !arrangement.is_top_level() {
            identity += &format!("|{}", arrangement.days_folder.join("/"));
        }
        let local = options.local_directory.as_deref();
        fn open<T>(local: Option<&Path>, make: impl FnOnce(&Path) -> Result<T>) -> Option<T> {
            local.and_then(|dir| make(dir).ok())
        }
        let inner = Inner {
            root,
            username: options.username,
            password: options.password,
            secrets,
            allows_insecure_transport: options.allows_insecure_transport,
            layout: FlatDatedLayout::default(),
            outbox: open(local, |d| PendingWrites::new(&identity, d)),
            mirror: open(local, |d| LocalMirror::new(&identity, d)),
            tombstones: open(local, |d| PendingDeletions::new(&identity, d)),
            clashes: open(local, |d| PendingConflicts::new(&identity, d)),
            log: open(local, |d| SyncLog::new(&identity, d)),
            state: Mutex::new(State { attachments: options.attachments, ..State::default() }),
            turns: Mutex::new(HashMap::new()),
        };
        Self { inner: Arc::new(inner) }
    }

    // MARK: State

    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn mirror(&self) -> Option<&LocalMirror> {
        self.inner.mirror.as_ref()
    }

    pub(crate) fn attachments(&self) -> AttachmentLocation {
        self.state().attachments.clone()
    }

    pub(crate) fn arrangement(&self) -> JournalArrangement {
        self.state().attachments.arrangement.clone()
    }

    pub(crate) fn live_client(&self) -> Option<WebDavClient> {
        self.state().client.clone()
    }

    pub(crate) fn require_client(&self) -> Result<WebDavClient> {
        self.live_client().ok_or_else(unreachable)
    }

    fn mirror_has_anything(&self) -> bool {
        self.mirror().is_some_and(|m| !m.known_paths().is_empty())
    }

    /// Whether the journal is being shown from the copy because the server
    /// could not be reached.
    pub fn is_serving_from_a_copy(&self) -> bool {
        let state = self.state();
        state.client.is_none() && state.last_attempt_failed
    }

    // MARK: Paths and addresses

    /// The journal path of a day's file.
    pub(crate) fn entry_path(&self, date: CalendarDate) -> String {
        let mut parts = self.arrangement().days_folder;
        parts.extend(self.inner.layout.relative_path(date));
        parts.join("/")
    }

    /// The day a journal path is the file of.
    pub(crate) fn date_for_path(&self, path: &str) -> Option<CalendarDate> {
        let arrangement = self.arrangement();
        if arrangement.is_pages_collection {
            return None;
        }
        let parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(str::to_owned).collect();
        let folder = &arrangement.days_folder;
        if parts.len() <= folder.len() || parts[..folder.len()] != folder[..] {
            return None;
        }
        self.inner.layout.date_for_relative_path(&parts[folder.len()..])
    }

    pub(crate) fn is_day(&self, path: &str) -> bool {
        self.date_for_path(path).is_some()
    }

    /// The address of the folder `components` below the root.
    pub(crate) fn collection(&self, components: &[String]) -> Url {
        let mut url = self.inner.root.clone();
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().extend(components).push("");
        }
        url
    }

    /// The address of the file at a journal path.
    pub(crate) fn url_for_path(&self, path: &str) -> Url {
        let mut url = self.inner.root.clone();
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop_if_empty().extend(path.split('/').filter(|p| !p.is_empty()));
        }
        url
    }

    /// The decoded file name at the end of an `href`.
    pub(crate) fn filename_of(href: &str) -> Option<String> {
        let trimmed = href.strip_suffix('/').unwrap_or(href);
        trimmed.rsplit('/').find(|p| !p.is_empty()).map(percent_decode_or_keep)
    }

    /// The journal path a Markdown link names: decoded, `.` and empty
    /// steps dropped. Also the key deletions are queued under.
    pub(crate) fn deletion_key(markdown_path: &str) -> String {
        percent_decode_or_keep(markdown_path)
            .split('/')
            .filter(|p| !p.is_empty() && *p != ".")
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The content type to send a file with.
    pub(crate) fn content_type_for_path(path: &str) -> &'static str {
        let extension = path.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
        match extension.as_str() {
            "md" => "text/markdown; charset=utf-8",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "gif" => "image/gif",
            "heic" => "image/heic",
            "webp" => "image/webp",
            "tiff" | "tif" => "image/tiff",
            "pdf" => "application/pdf",
            _ => "application/octet-stream",
        }
    }

    /// What the backend knows about the file at `path`.
    pub(crate) fn metadata_at(&self, path: &str, size: Option<u64>, modified: Option<DateTime<Utc>>) -> EntryMetadata {
        let state = self.state();
        let revision = state
            .revisions
            .get(path)
            .cloned()
            .or_else(|| self.mirror().and_then(|m| m.record(path)).and_then(|r| r.revision));
        EntryMetadata {
            revision: revision.map(EntryRevision),
            modified_at: modified,
            byte_count: size,
            publish_state: if state.pending.contains_key(path) { PublishState::Pending } else { PublishState::Published },
        }
    }

    // MARK: Connecting

    fn password(&self) -> Option<String> {
        self.inner.secrets.secret(&self.inner.password).ok().flatten().filter(|p| !p.is_empty())
    }

    fn check_transport(&self) -> Result<()> {
        match self.inner.root.scheme() {
            "https" => Ok(()),
            "http" if self.inner.allows_insecure_transport => Ok(()),
            "http" => Err(JournalStoreError::invalid(
                "Server Folder",
                "is plain HTTP, which would send your password in near-cleartext. Use https://, or turn on \"Allow plain HTTP\".",
            )),
            _ => Err(JournalStoreError::invalid("Server Folder", "must be an http:// or https:// address")),
        }
    }

    /// The connection, reconnecting if the last attempt failed; `None` when
    /// the server still cannot be reached. Sends what is waiting on
    /// reconnecting.
    pub(crate) async fn reconnect(&self) -> Option<WebDavClient> {
        if let Some(client) = self.live_client() {
            return Some(client);
        }
        let Some(password) = self.password() else {
            self.state().last_attempt_failed = true;
            return None;
        };
        let opened = WebDavClient::new(&self.inner.username, &password);
        if opened.list(&self.inner.root).await.is_err() {
            self.state().last_attempt_failed = true;
            return None;
        }
        {
            let mut state = self.state();
            state.client = Some(opened.clone());
            state.last_attempt_failed = false;
        }
        let _ = self.flush_all().await;
        Some(opened)
    }

    /// Puts writes left in the outbox by an earlier run back in memory.
    fn adopt_what_is_waiting(&self) {
        let Some(outbox) = &self.inner.outbox else { return };
        let mut state = self.state();
        for path in outbox.paths() {
            if state.pending.contains_key(&path) {
                continue;
            }
            if let Some(data) = outbox.data(&path) {
                state.pending.insert(path, data);
            }
        }
    }

    /// An older journal's `attachments` folder, kept when a new journal's
    /// default (`resources`) is not on the server.
    fn keeping_an_older_resources_folder(&self, listing: &[DavResource]) -> Option<AttachmentLocation> {
        let attachments = self.attachments();
        if attachments.subfolder != AttachmentLocation::NEW_JOURNAL_SUBFOLDER {
            return None;
        }
        let folders: BTreeSet<String> =
            listing.iter().filter(|r| r.is_collection).filter_map(|r| Self::filename_of(&r.href)).collect();
        if folders.contains(AttachmentLocation::NEW_JOURNAL_SUBFOLDER) || !folders.contains(AttachmentLocation::DEFAULT_SUBFOLDER) {
            return None;
        }
        Some(attachments.with_subfolder(AttachmentLocation::DEFAULT_SUBFOLDER))
    }

    // MARK: Reading

    /// The bytes held for `path`, not yet sent.
    pub(crate) fn pending_data(&self, path: &str) -> Option<Vec<u8>> {
        self.state().pending.get(path).cloned()
    }

    pub(crate) fn pending_text(&self, path: &str) -> Option<String> {
        self.pending_data(path).and_then(|d| String::from_utf8(d).ok())
    }

    pub(crate) fn unsent_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.state().pending.keys().cloned().collect();
        paths.sort();
        paths
    }

    pub(crate) fn unsent_byte_count(&self) -> u64 {
        self.state().pending.values().map(|d| d.len() as u64).sum()
    }

    pub(crate) fn remember_revision(&self, etag: &str, path: &str) {
        self.state().revisions.insert(path.to_owned(), etag.to_owned());
    }

    /// The copy of `path`, unless it is waiting to be deleted.
    pub(crate) fn copy_data(&self, path: &str) -> Option<Vec<u8>> {
        if self.is_queued_for_deletion(path) {
            return None;
        }
        self.mirror()?.data(path)
    }

    /// Whether the copy of `path` is the server's latest, as far as the
    /// last listing knows.
    fn is_current(&self, path: &str) -> bool {
        let Some(mirror) = self.mirror() else { return true };
        if !mirror.holds_what_it_records(path) {
            return false;
        }
        let Some(listed) = self.state().revisions.get(path).cloned() else { return true };
        mirror.record(path).and_then(|r| r.revision) == Some(listed)
    }

    /// The bytes at `path`: held, copied (if current), or fetched -- and the
    /// copy again when the server cannot be reached. `None` when not there.
    pub(crate) async fn read_data(&self, path: &str) -> Result<Option<Vec<u8>>> {
        if let Some(held) = self.pending_data(path) {
            return Ok(Some(held));
        }
        if let Some(copied) = self.copy_data(path) {
            if self.is_current(path) {
                return Ok(Some(copied));
            }
        }
        let Some(dav) = self.live_client() else { return Ok(self.copy_data(path)) };
        match dav.get_data(&self.url_for_path(path)).await {
            Ok(fetched) => {
                if let Some(etag) = &fetched.etag {
                    self.remember_revision(etag, path);
                }
                if let Some(mirror) = self.mirror() {
                    let _ = mirror.store(&fetched.data, path, fetched.etag.as_deref(), fetched.modified);
                }
                Ok(Some(fetched.data))
            }
            Err(JournalStoreError::LocationUnavailable { .. }) => {
                if let Some(mirror) = self.mirror() {
                    let _ = mirror.remove(path);
                }
                Ok(None)
            }
            Err(error) if error.is_transient() => match self.copy_data(path) {
                Some(copied) => Ok(Some(copied)),
                None => Err(error),
            },
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn read(&self, path: &str) -> Result<Option<String>> {
        Ok(self.read_data(path).await?.and_then(|d| String::from_utf8(d).ok()))
    }

    // MARK: Listing

    async fn listing(&self, dav: &WebDavClient) -> Result<Vec<EntrySummary>> {
        let arrangement = self.arrangement();
        if arrangement.is_pages_collection {
            return Ok(Vec::new());
        }
        let resources = dav.list(&self.collection(&arrangement.days_folder)).await?;
        let mut server_days = BTreeSet::new();
        let mut results = Vec::new();
        for resource in resources.iter().filter(|r| !r.is_collection) {
            let Some(name) = Self::filename_of(&resource.href) else { continue };
            let Some(date) = self.inner.layout.date_for_relative_path(&[name]) else { continue };
            let path = self.entry_path(date);
            if let Some(etag) = &resource.etag {
                self.remember_revision(etag, &path);
            }
            server_days.insert(path.clone());
            if let Some(mirror) = self.mirror() {
                let _ = mirror.note(&path, resource.etag.as_deref(), resource.last_modified, resource.content_length);
            }
            results.push(
                EntrySummary::new(self.inner.layout.entry_id(date), date)
                    .with_metadata(self.metadata_at(&path, resource.content_length, resource.last_modified)),
            );
        }
        if let Some(mirror) = self.mirror() {
            let _ = mirror.keep_only(&server_days, |p| self.is_day(p));
        }
        self.add_unsent_days(&mut results);
        Ok(results)
    }

    /// Adds the days written here and not sent yet.
    fn add_unsent_days(&self, results: &mut Vec<EntrySummary>) {
        let pending: Vec<(String, u64)> = self.state().pending.iter().map(|(p, d)| (p.clone(), d.len() as u64)).collect();
        for (path, size) in pending {
            let Some(date) = self.date_for_path(&path) else { continue };
            if results.iter().any(|s| s.date == date) {
                continue;
            }
            results.push(
                EntrySummary::new(self.inner.layout.entry_id(date), date)
                    .with_metadata(self.metadata_at(&path, Some(size), Some(Utc::now()))),
            );
        }
    }

    /// The days the copy knows, and those written here.
    fn offline_summaries(&self) -> Vec<EntrySummary> {
        let mut results = Vec::new();
        for path in self.mirror().map(LocalMirror::known_paths).unwrap_or_default() {
            if self.is_queued_for_deletion(&path) {
                continue;
            }
            let Some(date) = self.date_for_path(&path) else { continue };
            let record = self.mirror().and_then(|m| m.record(&path));
            results.push(EntrySummary::new(self.inner.layout.entry_id(date), date).with_metadata(self.metadata_at(
                &path,
                record.as_ref().map(|r| r.byte_count),
                record.and_then(|r| r.modified),
            )));
        }
        self.add_unsent_days(&mut results);
        results
    }

    // MARK: Writing

    /// Holds `data` for `path` until it is sent.
    pub(crate) fn hold(&self, data: &[u8], path: &str) {
        self.state().pending.insert(path.to_owned(), data.to_vec());
        if let Some(outbox) = &self.inner.outbox {
            let _ = outbox.hold(data, path);
        }
        if let Some(tombstones) = &self.inner.tombstones {
            let _ = tombstones.forget(path);
        }
    }

    /// Forgets what is held for `path` (it was sent, or given up).
    pub(crate) fn release(&self, path: &str) {
        {
            let mut state = self.state();
            state.pending.remove(path);
            state.quoted_for_sending.remove(path);
        }
        if let Some(outbox) = &self.inner.outbox {
            let _ = outbox.release(path);
        }
    }

    /// Creates the file at `path`, refusing if one is there. Held for later
    /// when the server cannot be reached.
    pub(crate) async fn create_at(&self, text: &str, path: &str) -> std::result::Result<(), CreateFailure> {
        let hold_new = || {
            if self.state().pending.contains_key(path) || self.mirror().is_some_and(|m| m.has_text(path)) {
                return Err(CreateFailure::AlreadyThere);
            }
            self.hold(text.as_bytes(), path);
            Ok(())
        };
        let Some(dav) = self.live_client() else { return hold_new() };
        let url = self.url_for_path(path);
        let already_there = match dav.exists(&url).await {
            Ok(there) => there,
            Err(error) if error.is_transient() => return hold_new(),
            Err(error) => return Err(error.into()),
        };
        if self.state().pending.contains_key(path) || already_there {
            return Err(CreateFailure::AlreadyThere);
        }
        let etag = match dav.put_data(text.as_bytes(), &url, "text/markdown; charset=utf-8", None, Some("*")).await {
            Ok(etag) => etag,
            Err(error) if error.is_transient() => return hold_new(),
            Err(error) => return Err(error.into()),
        };
        if let Some(etag) = &etag {
            self.remember_revision(etag, path);
        }
        if let Some(mirror) = self.mirror() {
            let _ = mirror.store(text.as_bytes(), path, etag.as_deref(), Some(Utc::now()));
        }
        Ok(())
    }

    /// Writes the file at `path`, quoting `revision`.
    pub(crate) async fn write_at(
        &self,
        text: &str,
        path: &str,
        revision: Option<&EntryRevision>,
        intent: SaveIntent,
    ) -> Result<EntryMetadata> {
        let size = Some(text.len() as u64);
        self.hold(text.as_bytes(), path);
        let in_background = {
            let mut state = self.state();
            if state.sends_in_the_background {
                if let Some(revision) = revision {
                    state.quoted_for_sending.entry(path.to_owned()).or_insert_with(|| revision.clone());
                }
            }
            state.sends_in_the_background
        };
        if intent == SaveIntent::Draft {
            return Ok(self.metadata_at(path, size, Some(Utc::now())));
        }
        if in_background {
            self.send_behind();
            return Ok(self.metadata_at(path, size, Some(Utc::now())));
        }
        match self.send(path, revision).await {
            Ok(()) => {}
            Err(error) if error.is_transient() => {}
            Err(JournalStoreError::Conflict { expected, actual }) => {
                if let Some(dav) = self.live_client() {
                    self.record_conflict(path, &dav).await;
                }
                return Err(JournalStoreError::Conflict { expected, actual });
            }
            Err(error) => return Err(error),
        }
        Ok(self.metadata_at(path, size, Some(Utc::now())))
    }

    /// Sends what is held for `path`, quoting `revision` (or the latest
    /// ETag known). Makes the folders on the way.
    pub(crate) async fn send(&self, path: &str, revision: Option<&EntryRevision>) -> Result<()> {
        let turn = {
            let mut turns = self.inner.turns.lock().unwrap_or_else(|p| p.into_inner());
            turns.entry(path.to_owned()).or_default().clone()
        };
        let _turn = turn.lock().await;

        let Some(data) = self.pending_data(path) else { return Ok(()) };
        let dav = self.require_client()?;
        let folders: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        let mut components = Vec::new();
        for folder in folders.iter().take(folders.len().saturating_sub(1)) {
            components.push((*folder).to_owned());
            dav.make_collection(&self.collection(&components)).await?;
        }
        let known = revision.map(|r| r.0.clone()).or_else(|| self.state().revisions.get(path).cloned()).or_else(|| {
            self.mirror().and_then(|m| m.record(path)).and_then(|r| r.revision)
        });
        let quoted = known.map(|r| self.following_own_writes(&r, path));
        let url = self.url_for_path(path);
        let etag = dav.put_data(&data, &url, Self::content_type_for_path(path), quoted.as_deref(), None).await?;

        // Some servers send no ETag on PUT; ask for it.
        let mut revision = etag;
        let mut stamped = Utc::now();
        if revision.is_none() {
            if let Ok(listed) = dav.list(&url).await {
                if let Some(first) = listed.into_iter().next() {
                    revision = first.etag;
                    if let Some(when) = first.last_modified {
                        stamped = when;
                    }
                }
            }
        }
        if let Some(mirror) = self.mirror() {
            if let Err(error) = mirror.store(&data, path, revision.as_deref(), Some(stamped)) {
                tracing::warn!(%error, path, "could not update the offline copy after sending");
            }
        }
        tracing::debug!(path, "sent to the server");
        if self.pending_data(path).as_deref() == Some(&data[..]) {
            self.release(path);
        }
        let mut state = self.state();
        if let (Some(from), Some(to)) = (&quoted, &revision) {
            if from != to {
                state.own_writes.entry(path.to_owned()).or_default().insert(from.clone(), to.clone());
            }
        }
        match revision {
            Some(revision) => state.revisions.insert(path.to_owned(), revision),
            None => state.revisions.remove(path),
        };
        Ok(())
    }

    /// `revision` moved forward through this backend's own writes.
    pub(crate) fn following_own_writes(&self, revision: &str, path: &str) -> String {
        let state = self.state();
        let mut current = revision.to_owned();
        for _ in 0..8 {
            match state.own_writes.get(path).and_then(|m| m.get(&current)) {
                Some(next) => current = next.clone(),
                None => break,
            }
        }
        current
    }

    /// Sends every held write and queued deletion.
    pub(crate) async fn flush_all(&self) -> Result<()> {
        let mut events = Vec::new();
        if let Some(dav) = self.live_client() {
            self.drain_deletions(&dav, &mut events).await;
        }
        for path in self.unsent_paths() {
            if self.is_unresolved(&path) {
                continue;
            }
            let size = self.pending_data(&path).map(|d| d.len() as u64);
            self.send(&path, None).await?;
            events.push(SyncEvent::new(path, SyncDirection::Sent, size));
        }
        if let Some(log) = &self.inner.log {
            let _ = log.append(&events);
        }
        Ok(())
    }

    // MARK: Deleting

    pub(crate) fn is_queued_for_deletion(&self, path: &str) -> bool {
        self.inner.tombstones.as_ref().is_some_and(|t| t.contains(path))
    }

    /// Deletes the file at `path`, or queues the deletion.
    pub(crate) async fn delete_at(&self, path: &str) {
        self.release(path);
        if let Some(mirror) = self.mirror() {
            let _ = mirror.remove(path);
        }
        self.state().revisions.remove(path);
        let queue = || {
            if let Some(tombstones) = &self.inner.tombstones {
                let _ = tombstones.queue(path);
            }
        };
        let Some(dav) = self.live_client() else { return queue() };
        match dav.delete(&self.url_for_path(path)).await {
            Ok(()) | Err(JournalStoreError::LocationUnavailable { .. }) => {
                if let Some(tombstones) = &self.inner.tombstones {
                    let _ = tombstones.forget(path);
                }
            }
            Err(_) => queue(),
        }
    }

    /// Sends the queued deletions, returning how many reached the server.
    pub(crate) async fn drain_deletions(&self, dav: &WebDavClient, events: &mut Vec<SyncEvent>) -> usize {
        let Some(tombstones) = &self.inner.tombstones else { return 0 };
        let mut sent = 0;
        for path in tombstones.paths() {
            if !PendingDeletions::is_safe(&path) {
                let _ = tombstones.forget(&path);
                continue;
            }
            match dav.delete(&self.url_for_path(&path)).await {
                Ok(()) | Err(JournalStoreError::LocationUnavailable { .. }) => {
                    let _ = tombstones.forget(&path);
                    sent += 1;
                    events.push(SyncEvent::new(path, SyncDirection::Deleted, None));
                }
                Err(_) => {}
            }
        }
        sent
    }
}

/// The error for "the server cannot be reached".
pub(crate) fn unreachable() -> JournalStoreError {
    JournalStoreError::Unreachable { reason: "This journal's server cannot be reached just now.".to_owned() }
}

fn with_trailing_slash(url: Url) -> Url {
    if url.path().ends_with('/') {
        return url;
    }
    let mut url = url;
    let path = format!("{}/", url.path());
    url.set_path(&path);
    url
}

#[async_trait::async_trait]
impl JournalBackend for WebDavBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            is_read_only: false,
            supports_deletion: true,
            emits_change_notifications: false,
            detects_conflicts: true,
            needs_network: true,
            has_publish_step: false,
            stores_attachments: true,
            searches_remotely: false,
        }
    }

    async fn open(&self) -> Result<OpenResult> {
        self.check_transport()?;
        self.adopt_what_is_waiting();
        let password = self.password().ok_or_else(|| JournalStoreError::AuthenticationRequired {
            reason: "No password is stored for this server.".to_owned(),
        })?;
        // With a copy, open at once; the first listing or sync connects.
        if self.mirror_has_anything() {
            let mut state = self.state();
            state.client = None;
            state.last_attempt_failed = false;
            return Ok(OpenResult::default());
        }
        let opened = WebDavClient::new(&self.inner.username, &password);
        let attempt = async {
            opened.make_collection(&self.inner.root).await?;
            let arrangement = self.arrangement();
            if !arrangement.is_top_level() {
                let mut components = Vec::new();
                for component in &arrangement.days_folder {
                    components.push(component.clone());
                    opened.make_collection(&self.collection(&components)).await?;
                }
            }
            opened.list(&self.inner.root).await
        };
        let listing = match attempt.await {
            Ok(listing) => listing,
            Err(error) if error.allows_opening_from_a_copy() && self.mirror_has_anything() => {
                let mut state = self.state();
                state.client = None;
                state.last_attempt_failed = true;
                return Ok(OpenResult::default());
            }
            Err(error) => return Err(error),
        };
        {
            let mut state = self.state();
            state.client = Some(opened);
            state.last_attempt_failed = false;
        }
        let _ = self.flush_all().await;
        let mut result = OpenResult::default();
        if let Some(kept) = self.keeping_an_older_resources_folder(&listing) {
            let subfolder = kept.subfolder.clone();
            self.state().attachments = kept;
            result.updated_settings =
                Some(BackendSettings::default().with(crate::WebDavKind::ATTACHMENT_FOLDER_KEY, SettingValue::Text(subfolder)));
        }
        Ok(result)
    }

    async fn close(&self) {
        let _ = self.flush_all().await;
        self.state().client = None;
    }

    async fn summaries(&self) -> Result<Vec<EntrySummary>> {
        let Some(dav) = self.live_client() else {
            if self.mirror_has_anything() {
                return Ok(self.offline_summaries());
            }
            return match self.reconnect().await {
                Some(connected) => self.listing(&connected).await,
                None => Ok(self.offline_summaries()),
            };
        };
        match self.listing(&dav).await {
            Ok(listed) => Ok(listed),
            Err(error) if error.allows_opening_from_a_copy() && self.mirror_has_anything() => {
                let mut state = self.state();
                state.client = None;
                state.last_attempt_failed = true;
                drop(state);
                Ok(self.offline_summaries())
            }
            Err(error) => Err(error),
        }
    }

    async fn entry(&self, id: &EntryId) -> Result<JournalEntry> {
        let date = self.inner.layout.date_for_entry_id(id).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))?;
        self.entry_on(date).await?.ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))
    }

    async fn entry_on(&self, date: CalendarDate) -> Result<Option<JournalEntry>> {
        let path = self.entry_path(date);
        let id = self.inner.layout.entry_id(date);
        if let Some(draft) = self.pending_text(&path) {
            let metadata = self.metadata_at(&path, Some(draft.len() as u64), Some(Utc::now()));
            return Ok(Some(JournalEntry { id, date, text: draft, metadata }));
        }
        let Some(text) = self.read(&path).await? else { return Ok(None) };
        let record = self.mirror().and_then(|m| m.record(&path));
        let mut metadata = self.metadata_at(&path, Some(text.len() as u64), record.as_ref().and_then(|r| r.modified));
        if !self.is_current(&path) {
            // Served from a copy that may be behind: quote its own revision,
            // so a save based on it is checked against the server.
            if self.mirror().is_some_and(|m| !m.holds_what_it_records(&path)) {
                metadata.revision = Some(EntryRevision("unverified-copy".to_owned()));
            } else if let Some(copied) = record.and_then(|r| r.revision) {
                metadata.revision = Some(EntryRevision(copied));
            }
        }
        Ok(Some(JournalEntry { id, date, text, metadata }))
    }

    async fn create(&self, date: CalendarDate, text: &str) -> Result<JournalEntry> {
        let path = self.entry_path(date);
        match self.create_at(text, &path).await {
            Ok(()) => {}
            Err(CreateFailure::AlreadyThere) => return Err(JournalStoreError::EntryAlreadyExists(date)),
            Err(CreateFailure::Failed(error)) => return Err(error),
        }
        let metadata = self.metadata_at(&path, Some(text.len() as u64), Some(Utc::now()));
        Ok(JournalEntry { id: self.inner.layout.entry_id(date), date, text: text.to_owned(), metadata })
    }

    async fn write(&self, text: &str, id: &EntryId, expecting: Option<&EntryRevision>, intent: SaveIntent) -> Result<EntryMetadata> {
        let date = self.inner.layout.date_for_entry_id(id).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))?;
        self.write_at(text, &self.entry_path(date), expecting, intent).await
    }

    async fn flush(&self) -> Result<()> {
        self.flush_all().await
    }

    async fn delete(&self, id: &EntryId) -> Result<()> {
        let date = self.inner.layout.date_for_entry_id(id).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))?;
        self.delete_at(&self.entry_path(date)).await;
        Ok(())
    }

    async fn changes(&self) -> futures::stream::BoxStream<'static, BackendChange> {
        // A server cannot tell us; the app syncs instead.
        Box::pin(futures::stream::empty())
    }

    fn as_journal_settings_store(&self) -> Option<&dyn JournalSettingsStore> {
        Some(self)
    }

    fn as_repository_store(&self) -> Option<&dyn RepositoryStore> {
        Some(self)
    }

    fn as_page_store(&self) -> Option<&dyn PageStore> {
        Some(self)
    }

    fn as_attachment_store(&self) -> Option<&dyn AttachmentStore> {
        Some(self)
    }

    fn as_foreign_file_store(&self) -> Option<&dyn ForeignFileStore> {
        Some(self)
    }

    fn as_syncing_store(&self) -> Option<&dyn SyncingStore> {
        Some(self)
    }

    fn as_offline_aware(&self) -> Option<&dyn OfflineAwareStore> {
        Some(self)
    }

    fn as_background_sending(&self) -> Option<&dyn BackgroundSending> {
        Some(self)
    }
}
