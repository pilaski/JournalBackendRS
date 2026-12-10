//! Noticing changes made to the folder by someone else.
//!
//! What changed is always worked out the same way: each watched file's
//! revision is compared with the last look. Changes this backend made itself
//! are recorded as they happen, so they are never reported back to it.
//!
//! *When* to look comes from two places:
//!
//! - With the `watch` feature (the default), the platform's file-system
//!   events (FSEvents, inotify, ReadDirectoryChangesW, through the `notify`
//!   crate) wake a look shortly after something in the folder changes. This
//!   is the counterpart of the Swift version's file-system events and
//!   `NSFilePresenter` on Apple platforms. Events can still be missed (on
//!   network shares, or when the platform's queue overflows), so a slow
//!   timer stays on as a safety net.
//! - Otherwise, or when the events cannot be had for this folder, the folder
//!   is looked at on a timer (every five seconds by default), exactly as the
//!   Swift version does away from Apple platforms.
//!
//! Events only *wake* a look; they are not interpreted. That keeps one source
//! of truth, makes bursts (a sync tool writing fifty files) cost one look,
//! and is why no debouncing crate is needed: a short pause after the first
//! event lets the burst settle.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::stream::BoxStream;
use journal_store::backend::{BackendChange, EntryLayout, JournalSettings};
use tokio::sync::{mpsc, Notify};
use tokio_stream_shim::UnboundedReceiverStream;

use crate::backend::Inner;
use crate::coordination::name_behind_placeholder;
use crate::LocalFolderBackend;

impl LocalFolderBackend {
    /// Starts (or restarts) watching, returning the stream of changes.
    pub(crate) fn start_changes(&self) -> BoxStream<'static, BackendChange> {
        let (sender, receiver) = mpsc::unbounded_channel();
        {
            let revisions = current_revisions(&self.inner);
            let mut state = self.inner.state();
            state.changes = Some(sender);
            state.watched_revisions = revisions;
        }
        self.start_looking();
        Box::pin(UnboundedReceiverStream::new(receiver))
    }

    /// Stops watching and ends the stream.
    pub(crate) fn stop_watching(&self) {
        let mut state = self.inner.state();
        if let Some(task) = state.looking.take() {
            task.abort();
        }
        state.changes = None;
    }

    fn start_looking(&self) {
        if self.inner.state().looking.is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("no tokio runtime: changes are only found by look_for_changes");
            return;
        };
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let interval = self.inner.look_interval;
        let task = runtime.spawn(async move {
            // Woken by the file-system watcher; a wake that comes while a
            // look is under way is kept for the next round.
            let wake = Arc::new(Notify::new());
            let mut events = FolderEvents::new(wake.clone());
            loop {
                // Follow the folders as they are now: the days or pages
                // folder may be created or moved while the journal is open.
                let Some(folders) = weak.upgrade().map(|inner| watched_folders(&inner)) else { return };
                let waiting = if events.watch(&folders) { interval.max(SAFETY_NET_LOOK_INTERVAL) } else { interval };
                tokio::select! {
                    () = tokio::time::sleep(waiting) => {}
                    () = wake.notified() => tokio::time::sleep(SETTLING_TIME).await,
                }
                let Some(inner) = weak.upgrade() else { return };
                folder_may_have_changed(&inner);
            }
        });
        self.inner.state().looking = Some(task);
    }

    /// Records a change this backend made, so the next look does not report
    /// it.
    pub(crate) fn note_own_change(&self, path: &Path) {
        let inner = &self.inner;
        if inner.state().changes.is_none() {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let revision = Inner::metadata_at(path).revision.map(|r| r.0);
        if name == JournalSettings::FILE_NAME {
            let at_top = inner.require_folder().ok().as_deref() == path.parent();
            let key = if at_top { format!("/{name}") } else { name };
            let mut state = inner.state();
            match revision {
                Some(r) => state.watched_revisions.insert(key, r),
                None => state.watched_revisions.remove(&key),
            };
            return;
        }
        let mut state = inner.state();
        if !state.watched_revisions.contains_key(&name) && !is_watched_document(&name) {
            return;
        }
        if path.exists() {
            state.watched_revisions.insert(name, revision.unwrap_or_else(|| "?".to_owned()));
        } else {
            state.watched_revisions.remove(&name);
        }
    }

    /// Looks at the folder now, reporting what changed since the last look.
    /// Normally the timer does this; exposed for tests and for apps that
    /// know better when to look (on returning to the foreground, say).
    pub fn look_for_changes(&self) {
        folder_may_have_changed(&self.inner);
    }
}

/// How often the folder is still looked at while file-system events arrive:
/// only to catch what the events missed.
const SAFETY_NET_LOOK_INTERVAL: Duration = Duration::from_secs(60);

/// How long a look waits after the first event, so a burst of changes is
/// looked at once.
const SETTLING_TIME: Duration = Duration::from_millis(150);

/// The folders whose files are watched: the journal folder (for its settings
/// file) and the days and pages folders.
fn watched_folders(inner: &Inner) -> Vec<PathBuf> {
    let arrangement = inner.arrangement();
    let candidates = [inner.require_folder().ok(), inner.days_directory().ok(), inner.directory(&arrangement.pages_folder).ok()];
    let mut folders: Vec<PathBuf> = Vec::new();
    for folder in candidates.into_iter().flatten() {
        if folder.is_dir() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

/// The platform's file-system events for a few folders, waking a [`Notify`].
#[cfg(feature = "watch")]
struct FolderEvents {
    wake: Arc<Notify>,
    /// The watcher and the folders it watches, once one could be made.
    watcher: Option<(notify::RecommendedWatcher, Vec<PathBuf>)>,
    /// Set when making a watcher failed, so it is not retried every round.
    unavailable: bool,
}

#[cfg(feature = "watch")]
impl FolderEvents {
    fn new(wake: Arc<Notify>) -> Self {
        Self { wake, watcher: None, unavailable: false }
    }

    /// Watches exactly `folders` (non-recursively), returning whether events
    /// are coming in for all of them.
    fn watch(&mut self, folders: &[PathBuf]) -> bool {
        use notify::{EventKind, RecursiveMode, Watcher};

        if self.unavailable {
            return false;
        }
        if let Some((_, watching)) = &self.watcher {
            if watching == folders {
                return true;
            }
        }
        self.watcher = None;
        let wake = self.wake.clone();
        let made = notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            // Reading a file (as a look does) must not wake another look.
            Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
            Ok(_) => wake.notify_one(),
            // An overflowed queue or a lost watch: look, to be safe.
            Err(error) => {
                tracing::debug!(%error, "file-system watcher reported an error");
                wake.notify_one();
            }
        });
        let mut watcher = match made {
            Ok(watcher) => watcher,
            Err(error) => {
                tracing::info!(%error, "file-system events unavailable; looking for changes on a timer");
                self.unavailable = true;
                return false;
            }
        };
        for folder in folders {
            if let Err(error) = watcher.watch(folder, RecursiveMode::NonRecursive) {
                tracing::info!(%error, folder = %folder.display(), "cannot watch folder; looking for changes on a timer");
                return false;
            }
        }
        tracing::debug!(?folders, "watching for file-system events");
        self.watcher = Some((watcher, folders.to_vec()));
        true
    }
}

/// Without the `watch` feature: no events, only the timer.
#[cfg(not(feature = "watch"))]
struct FolderEvents;

#[cfg(not(feature = "watch"))]
impl FolderEvents {
    fn new(_wake: Arc<Notify>) -> Self {
        Self
    }

    fn watch(&mut self, _folders: &[PathBuf]) -> bool {
        false
    }
}

/// Compares the folder with the last look and reports the differences.
fn folder_may_have_changed(inner: &Inner) {
    if inner.state().changes.is_none() {
        return;
    }
    let now = current_revisions(inner);
    let mut state = inner.state();
    let Some(sender) = state.changes.clone() else { return };
    let before = std::mem::replace(&mut state.watched_revisions, now.clone());
    drop(state);
    if now == before {
        return;
    }
    let mut pages_changed = false;
    let names: BTreeSet<&String> = now.keys().chain(before.keys()).collect();
    for name in names {
        if now.get(name) == before.get(name) {
            continue;
        }
        match inner.layout.date_for_relative_path(std::slice::from_ref(name)) {
            Some(date) => {
                let id = inner.layout.entry_id(date);
                let change = if now.contains_key(name) { BackendChange::EntryChanged(id) } else { BackendChange::EntryRemoved(id) };
                let _ = sender.send(change);
            }
            None => pages_changed = true,
        }
    }
    if pages_changed {
        let _ = sender.send(BackendChange::ListInvalidated);
    }
}

/// The revision of every watched file: Markdown in the days and pages
/// folders (placeholders count, as "placeholder"), and both settings files.
fn current_revisions(inner: &Inner) -> HashMap<String, String> {
    let mut revisions = HashMap::new();
    let arrangement = inner.arrangement();
    let mut folders: Vec<PathBuf> = Vec::new();
    if let Ok(days) = inner.days_directory() {
        folders.push(days);
    }
    if let Ok(pages) = inner.directory(&arrangement.pages_folder) {
        if !folders.contains(&pages) {
            folders.push(pages);
        }
    }
    for folder in &folders {
        for name in Inner::names_in(folder).unwrap_or_default() {
            if let Some(real) = name_behind_placeholder(&name) {
                if is_watched_document(&real) {
                    revisions.entry(real).or_insert_with(|| "placeholder".to_owned());
                }
                continue;
            }
            if !is_watched_document(&name) {
                continue;
            }
            let revision = Inner::metadata_at(&folder.join(&name)).revision.map_or_else(|| "?".to_owned(), |r| r.0);
            revisions.insert(name, revision);
        }
    }
    let root = inner.require_folder().ok();
    for folder in [inner.days_directory().ok(), root.clone()].into_iter().flatten() {
        let key = if Some(&folder) == root.as_ref() {
            format!("/{}", JournalSettings::FILE_NAME)
        } else {
            JournalSettings::FILE_NAME.to_owned()
        };
        if let Some(revision) = Inner::metadata_at(&folder.join(JournalSettings::FILE_NAME)).revision {
            revisions.insert(key, revision.0);
        }
    }
    revisions
}

/// Whether a file name is one the watcher reports on.
fn is_watched_document(name: &str) -> bool {
    !name.starts_with('.') && name.to_lowercase().ends_with(".md")
}

/// A `Stream` over a tokio unbounded receiver (the few lines of
/// `tokio-stream` this crate needs, without the dependency).
mod tokio_stream_shim {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use futures::Stream;
    use tokio::sync::mpsc::UnboundedReceiver;

    /// A stream of what an unbounded channel receives.
    pub struct UnboundedReceiverStream<T> {
        receiver: UnboundedReceiver<T>,
    }

    impl<T> UnboundedReceiverStream<T> {
        /// Wraps a receiver.
        pub fn new(receiver: UnboundedReceiver<T>) -> Self {
            Self { receiver }
        }
    }

    impl<T> Stream for UnboundedReceiverStream<T> {
        type Item = T;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
            self.receiver.poll_recv(cx)
        }
    }
}
