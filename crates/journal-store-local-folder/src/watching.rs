//! Noticing changes made to the folder by someone else.
//!
//! The folder is looked at every few seconds and each watched file's
//! revision compared with the last look. (On Apple platforms the Swift
//! version is woken by file-system events and `NSFilePresenter`; elsewhere it
//! looks on a timer exactly like this.) Changes this backend made itself are
//! recorded as they happen, so they are never reported back to it.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use futures::stream::BoxStream;
use journal_store::backend::{BackendChange, EntryLayout, JournalSettings};
use tokio::sync::mpsc;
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
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let interval = self.inner.look_interval;
        let task = runtime.spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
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
