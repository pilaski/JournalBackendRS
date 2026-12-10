//! Bringing the copy and the server together: sending what waits, fetching
//! what changed, dropping what went, and keeping clashes for the user.
//!
//! A clash on a day whose notes are separate timed headings is first merged
//! note by note ([`timed_day_merge`]); a clash on a journal settings file
//! key by key ([`journal_file_merge`]). Only what cannot be merged that way
//! is put to the user.

use std::collections::{BTreeSet, HashMap};

use async_trait::async_trait;
use chrono::Utc;
use futures::future::join_all;
use futures::FutureExt;
use journal_store::backend::local_store::{ConflictOther, MirrorRecord, SyncDirection, SyncEvent};
use journal_store::backend::{
    journal_file_merge, BackgroundSending, ConflictChoice, HeldFile, JournalArrangement, JournalSettings, OfflineAwareStore,
    SyncConflict, SyncReport, SyncState, SyncingStore, WaitingChange, WaitingKind,
};
use journal_store::text::{text_comparison, timed_day_merge};
use journal_store::{EntryRevision, JournalStoreError, Result};

use crate::backend::unreachable;
use crate::client::WebDavClient;
use crate::multistatus::DavResource;
use crate::WebDavBackend;

/// How many files are fetched at once.
const FETCH_WIDTH: usize = 6;

/// How a settings-file clash went.
enum SettingsMerge {
    Sent,
    Later,
    Unmergeable,
}

/// How a timed-day clash went.
enum DayMerge {
    Sent,
    Later,
    Question,
}

impl WebDavBackend {
    /// One full sync: sends what waits, lists the server, fetches what is
    /// newer there, and drops copies of files that are gone.
    pub async fn sync_now(&self) -> Result<SyncReport> {
        let dav = self.reconnect().await.ok_or_else(unreachable)?;
        self.tidy_identical_clashes();
        let settings_path = self.settings_path();
        if self.is_unresolved(&settings_path) {
            self.release(&settings_path);
            if let Some(clashes) = &self.inner.clashes {
                let _ = clashes.resolve(&settings_path);
            }
        }
        let mut report = SyncReport::default();
        let mut events = Vec::new();
        self.send_out(&dav, &mut report, &mut events).await?;
        let listed = self.list_everything(&dav).await?;
        let mut stale = Vec::new();
        for (path, resource) in &listed {
            if self.needs_fetching(path, resource) {
                stale.push(path.clone());
                if let Some(etag) = &resource.etag {
                    self.remember_revision(etag, path);
                }
            } else {
                self.note(resource, path);
            }
        }
        report.fetched = self.fetch(&stale, &dav, &mut events).await;
        report.pruned = self.prune(&listed.keys().cloned().collect(), &mut events);
        if let Some(mirror) = self.mirror() {
            let _ = mirror.record_sync(Utc::now());
        }
        if let Some(log) = &self.inner.log {
            if let Err(error) = log.append(&events) {
                tracing::warn!(%error, "could not append to the sync log");
            }
        }
        tracing::info!(
            sent = report.sent,
            fetched = report.fetched,
            deleted = report.deleted,
            pruned = report.pruned,
            conflicted = report.conflicted,
            "WebDAV sync finished"
        );
        Ok(report)
    }

    /// Sends queued deletions and held writes, merging or recording clashes.
    /// Stops at the first transient failure (the server went away).
    async fn send_out(&self, dav: &WebDavClient, report: &mut SyncReport, events: &mut Vec<SyncEvent>) -> Result<()> {
        report.deleted += self.drain_deletions(dav, events).await;
        for path in self.unsent_paths() {
            if self.is_unresolved(&path) {
                report.conflicted += 1;
                continue;
            }
            let size = self.pending_data(&path).map(|d| d.len() as u64);
            let quoted = self.state().quoted_for_sending.get(&path).cloned();
            match self.send(&path, quoted.as_ref()).await {
                Ok(()) => {
                    report.sent += 1;
                    events.push(SyncEvent::new(path, SyncDirection::Sent, size));
                }
                Err(JournalStoreError::Conflict { .. }) if self.is_settings_file(&path) => {
                    match self.merge_settings_file(&path, dav).await {
                        SettingsMerge::Sent => {
                            report.sent += 1;
                            events.push(SyncEvent::new(path, SyncDirection::Sent, size));
                        }
                        SettingsMerge::Later => {}
                        SettingsMerge::Unmergeable => self.release(&path),
                    }
                }
                Err(JournalStoreError::Conflict { .. }) => match self.merge_timed_day(&path, dav).await {
                    DayMerge::Sent => {
                        report.sent += 1;
                        events.push(SyncEvent::new(path, SyncDirection::Sent, size));
                    }
                    DayMerge::Later => {}
                    DayMerge::Question => {
                        self.record_conflict(&path, dav).await;
                        report.conflicted += 1;
                        events.push(SyncEvent::new(path, SyncDirection::Conflicted, size));
                    }
                },
                Err(error) if !error.is_transient() => report.conflicted += 1,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    // MARK: Sending behind the editor

    /// Starts the sending task, or asks the running one to go round again.
    pub(crate) fn send_behind(&self) {
        let mut state = self.state();
        state.send_again = true;
        if state.sender.is_some() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let backend = self.clone();
        let task = runtime.spawn(async move { backend.send_until_settled().await });
        state.sender = Some(task.map(|_| ()).boxed().shared());
    }

    async fn send_until_settled(&self) {
        loop {
            {
                let mut state = self.state();
                if !state.send_again {
                    state.sender = None;
                    return;
                }
                state.send_again = false;
            }
            self.send_once().await;
        }
    }

    async fn send_once(&self) {
        let nothing_waits = self.unsent_paths().is_empty() && self.inner.tombstones.as_ref().map_or(true, |t| t.is_empty());
        if nothing_waits {
            return;
        }
        let Some(dav) = self.reconnect().await else { return };
        let mut report = SyncReport::default();
        let mut events = Vec::new();
        // A failure here just leaves the writes held for the next attempt.
        let _ = self.send_out(&dav, &mut report, &mut events).await;
        if let Some(log) = &self.inner.log {
            let _ = log.append(&events);
        }
    }

    // MARK: Clashes

    /// The clashes worth asking about: not ones this device's own write
    /// already settled, nor ones whose two sides read the same.
    fn answerable_clashes(&self) -> Vec<String> {
        let Some(clashes) = &self.inner.clashes else { return Vec::new() };
        clashes
            .paths()
            .into_iter()
            .filter(|path| {
                if self.is_settled_own_write(path) {
                    return false;
                }
                let Some(other) = clashes.other(path) else { return true };
                let (Some(theirs), Some(ours)) = (other.text().filter(|_| !other.data.is_empty()), self.pending_text(path))
                else {
                    return true;
                };
                !text_comparison::are_the_same(&ours, &theirs)
            })
            .collect()
    }

    pub(crate) fn is_unresolved(&self, path: &str) -> bool {
        self.inner.clashes.as_ref().is_some_and(|c| c.contains(path))
    }

    /// Records a clash on `path`, keeping the server's version -- unless
    /// the server's version reads the same as ours, which settles it.
    pub(crate) async fn record_conflict(&self, path: &str, dav: &WebDavClient) {
        let Some(clashes) = &self.inner.clashes else { return };
        let Ok(fetched) = dav.get_data(&self.url_for_path(path)).await else {
            let _ = clashes.record(&ConflictOther { data: Vec::new(), revision: None, noticed_at: Utc::now() }, path);
            return;
        };
        let theirs = String::from_utf8(fetched.data.clone()).ok();
        if let (Some(ours), Some(theirs)) = (self.pending_text(path), theirs) {
            if text_comparison::are_the_same(&ours, &theirs) {
                self.release(path);
                if let Some(mirror) = self.mirror() {
                    let _ = mirror.store(&fetched.data, path, fetched.etag.as_deref(), fetched.modified);
                }
                if let Some(etag) = &fetched.etag {
                    self.remember_revision(etag, path);
                }
                let _ = clashes.resolve(path);
                return;
            }
        }
        let _ = clashes.record(&ConflictOther { data: fetched.data, revision: fetched.etag.clone(), noticed_at: Utc::now() }, path);
        if let Some(etag) = &fetched.etag {
            self.remember_revision(etag, path);
        }
    }

    /// Settles clashes that turned out not to be: our own write already
    /// there, or both sides reading the same.
    fn tidy_identical_clashes(&self) {
        let Some(clashes) = &self.inner.clashes else { return };
        for path in clashes.paths() {
            if self.is_settled_own_write(&path) {
                let _ = clashes.resolve(&path);
            }
        }
        for path in clashes.paths() {
            let Some(other) = clashes.other(&path) else { continue };
            let (Some(theirs), Some(ours)) = (other.text().filter(|_| !other.data.is_empty()), self.pending_text(&path)) else {
                continue;
            };
            if !text_comparison::are_the_same(&ours, &theirs) {
                continue;
            }
            self.release(&path);
            if let Some(mirror) = self.mirror() {
                let _ = mirror.store(&other.data, &path, other.revision.as_deref(), Some(Utc::now()));
            }
            if let Some(revision) = &other.revision {
                self.remember_revision(revision, &path);
            }
            let _ = clashes.resolve(&path);
        }
    }

    /// Whether a recorded clash is only our own sent write coming back.
    fn is_settled_own_write(&self, path: &str) -> bool {
        if self.pending_data(path).is_some() {
            return false;
        }
        let Some(other) = self.inner.clashes.as_ref().and_then(|c| c.other(path)) else { return false };
        let (Some(theirs), Some(copy)) = (other.text().filter(|_| !other.data.is_empty()), self.mirror().and_then(|m| m.text(path)))
        else {
            return false;
        };
        text_comparison::are_the_same(&copy, &theirs)
    }

    fn is_settings_file(&self, path: &str) -> bool {
        path == self.settings_path() || path == JournalSettings::FILE_NAME
    }

    /// Merges our settings file with the server's, key by key.
    async fn merge_settings_file(&self, path: &str, dav: &WebDavClient) -> SettingsMerge {
        let Some(ours) = self.pending_data(path) else { return SettingsMerge::Unmergeable };
        let base = self.copy_data(path);
        let theirs = match dav.get_data(&self.url_for_path(path)).await {
            Ok(theirs) => theirs,
            Err(error) if error.is_transient() => return SettingsMerge::Later,
            Err(_) => return SettingsMerge::Unmergeable,
        };
        let Some(merged) = journal_file_merge::merge(base.as_deref(), &ours, &theirs.data) else {
            return SettingsMerge::Unmergeable;
        };
        if let Some(mirror) = self.mirror() {
            let _ = mirror.store(&theirs.data, path, theirs.etag.as_deref(), theirs.modified);
        }
        self.hold(&merged, path);
        let quoted = theirs.etag.clone().map(EntryRevision);
        {
            let mut state = self.state();
            match &quoted {
                Some(revision) => state.quoted_for_sending.insert(path.to_owned(), revision.clone()),
                None => state.quoted_for_sending.remove(path),
            };
        }
        match self.send(path, quoted.as_ref()).await {
            Ok(()) => SettingsMerge::Sent,
            Err(_) => SettingsMerge::Later,
        }
    }

    /// Merges a day changed on both sides, note by note, when each side
    /// changed different timed notes.
    async fn merge_timed_day(&self, path: &str, dav: &WebDavClient) -> DayMerge {
        if !self.is_day(path) {
            return DayMerge::Question;
        }
        let Some(held) = self.pending_data(path) else { return DayMerge::Question };
        let Ok(mine) = String::from_utf8(held.clone()) else { return DayMerge::Question };
        let quoted = self.state().quoted_for_sending.get(path).map(|r| r.0.clone());
        // The base is the version our write started from: the copy, if the
        // revision the editor quoted is the copy's.
        let base = match self.mirror().and_then(|m| m.record(path)) {
            Some(record) => {
                let (Some(quoted), Some(copy)) = (quoted, self.mirror().and_then(|m| m.text(path))) else {
                    return DayMerge::Question;
                };
                if Some(self.following_own_writes(&quoted, path)) != record.revision {
                    return DayMerge::Question;
                }
                copy
            }
            None if quoted.is_none() => String::new(),
            None => return DayMerge::Question,
        };
        let Ok(fetched) = dav.get_data(&self.url_for_path(path)).await else { return DayMerge::Question };
        let Ok(theirs) = String::from_utf8(fetched.data) else { return DayMerge::Question };
        let Some(merged) = timed_day_merge::merged(&base, &mine, &theirs) else { return DayMerge::Question };
        // The editor saved again meanwhile: try with that next time.
        if self.pending_data(path).as_deref() != Some(&held[..]) {
            return DayMerge::Later;
        }
        self.hold(merged.as_bytes(), path);
        match self.send(path, fetched.etag.map(EntryRevision).as_ref()).await {
            Ok(()) => DayMerge::Sent,
            Err(error) if error.is_transient() => DayMerge::Later,
            Err(_) => DayMerge::Question,
        }
    }

    // MARK: Listing and fetching

    /// Every file sync cares about, by journal path: days, pages, journal
    /// settings, resources beside notes and in the resources folders.
    async fn list_everything(&self, dav: &WebDavClient) -> Result<HashMap<String, DavResource>> {
        let arrangement = self.arrangement();
        let attachments = self.attachments();
        let mut found = HashMap::new();
        let mut listed: Vec<(Vec<String>, DavResource)> = dav
            .list(&self.collection(&arrangement.days_folder))
            .await?
            .into_iter()
            .map(|r| (arrangement.days_folder.clone(), r))
            .collect();
        if arrangement.days_folder != arrangement.pages_folder {
            listed.extend(self.listing_of(&arrangement.pages_folder, dav).await?);
        }
        for (folder, resource) in listed {
            if resource.is_collection {
                continue;
            }
            let Some(name) = Self::filename_of(&resource.href) else { continue };
            let path = JournalArrangement::path(&name, &folder);
            if let Some(date) = self.date_for_path(&path) {
                found.insert(self.entry_path(date), resource);
            } else if self.is_page_path(&path)
                || attachments.is_beside_resource_path(&path)
                || self.is_journal_settings_path(&path)
            {
                found.insert(path, resource);
            }
        }
        for folder in attachments.resource_folders() {
            let pictures = match dav.list(&self.collection(&folder)).await {
                Ok(pictures) => pictures,
                Err(JournalStoreError::LocationUnavailable { .. }) => Vec::new(),
                Err(error) => return Err(error),
            };
            for resource in pictures.into_iter().filter(|r| !r.is_collection) {
                let Some(name) = Self::filename_of(&resource.href).filter(|n| !n.starts_with('.')) else { continue };
                found.insert(Self::deletion_key(&JournalArrangement::path(&name, &folder)), resource);
            }
        }
        Ok(found)
    }

    fn note(&self, resource: &DavResource, path: &str) {
        if let Some(etag) = &resource.etag {
            self.remember_revision(etag, path);
        }
        if let Some(mirror) = self.mirror() {
            let _ = mirror.note(path, resource.etag.as_deref(), resource.last_modified, resource.content_length);
        }
    }

    fn needs_fetching(&self, path: &str, resource: &DavResource) -> bool {
        if self.pending_data(path).is_some() || self.is_queued_for_deletion(path) || self.is_unresolved(path) {
            return false;
        }
        let Some(mirror) = self.mirror() else { return false };
        if !mirror.holds_what_it_records(path) {
            return true;
        }
        is_behind(mirror.record(path).as_ref(), mirror.has_text(path), resource)
    }

    /// Fetches `paths` into the copy, a few at a time.
    async fn fetch(&self, paths: &[String], dav: &WebDavClient, events: &mut Vec<SyncEvent>) -> usize {
        let mut fetched = 0;
        for batch in paths.chunks(FETCH_WIDTH) {
            let results = join_all(batch.iter().map(|path| {
                let url = self.url_for_path(path);
                async move { dav.get_data(&url).await.ok().map(|f| (path.clone(), f)) }
            }))
            .await;
            for (path, result) in results.into_iter().flatten() {
                if let Some(mirror) = self.mirror() {
                    let _ = mirror.store(&result.data, &path, result.etag.as_deref(), result.modified);
                }
                if let Some(etag) = &result.etag {
                    self.remember_revision(etag, &path);
                }
                fetched += 1;
                events.push(SyncEvent::new(path, SyncDirection::Fetched, Some(result.data.len() as u64)));
            }
        }
        fetched
    }

    /// Drops copies of files no longer on the server.
    fn prune(&self, listed: &BTreeSet<String>, events: &mut Vec<SyncEvent>) -> usize {
        let Some(mirror) = self.mirror() else { return 0 };
        let attachments = self.attachments();
        let before: BTreeSet<String> = mirror.known_paths().into_iter().collect();
        let _ = mirror.keep_only(listed, |p| self.is_day(p) || self.is_page_path(p) || attachments.holds(p));
        let after: BTreeSet<String> = mirror.known_paths().into_iter().collect();
        let gone: Vec<String> = before.difference(&after).cloned().collect();
        for path in &gone {
            events.push(SyncEvent::new(path.clone(), SyncDirection::Pruned, None));
        }
        gone.len()
    }
}

/// Whether a listed file is newer than the copy: by ETag when both have
/// one, else by size, else by date (a second's slack).
pub(crate) fn is_behind(copy: Option<&MirrorRecord>, has_body: bool, listed: &DavResource) -> bool {
    let Some(record) = copy.filter(|_| has_body) else { return true };
    if let (Some(etag), Some(known)) = (&listed.etag, &record.revision) {
        return etag != known;
    }
    if let Some(size) = listed.content_length {
        if size != record.byte_count {
            return true;
        }
    }
    if let (Some(there), Some(here)) = (listed.last_modified, record.modified) {
        return (there - here).num_milliseconds() > 1000;
    }
    listed.content_length.is_none()
}

#[async_trait]
impl SyncingStore for WebDavBackend {
    async fn sync(&self) -> Result<SyncReport> {
        self.sync_now().await
    }

    async fn sync_state(&self) -> SyncState {
        let mirror = self.mirror();
        SyncState {
            is_serving_from_a_copy: self.is_serving_from_a_copy(),
            last_synced_at: mirror.and_then(|m| m.last_synced_at()),
            copied_files: mirror.map_or(0, |m| m.known_paths().len()),
            copied_bytes: mirror.map_or(0, |m| m.byte_count()),
            waiting_files: self.unsent_paths().len(),
            waiting_bytes: self.unsent_byte_count(),
            waiting_deletions: self.inner.tombstones.as_ref().map_or(0, |t| t.paths().len()),
            waiting_decisions: self.answerable_clashes().len(),
        }
    }

    async fn conflicts(&self) -> Vec<SyncConflict> {
        let Some(clashes) = &self.inner.clashes else { return Vec::new() };
        self.answerable_clashes()
            .into_iter()
            .filter_map(|path| {
                let other = clashes.other(&path)?;
                Some(SyncConflict {
                    mine: self.pending_text(&path),
                    theirs: other.text().filter(|_| !other.data.is_empty()),
                    noticed_at: other.noticed_at,
                    path,
                })
            })
            .collect()
    }

    async fn recent_activity(&self) -> Vec<SyncEvent> {
        self.inner.log.as_ref().map(|l| l.events()).unwrap_or_default()
    }

    async fn held_files(&self) -> Vec<HeldFile> {
        let Some(mirror) = self.mirror() else { return Vec::new() };
        mirror
            .known_paths()
            .into_iter()
            .map(|path| {
                let record = mirror.record(&path);
                HeldFile {
                    byte_count: record.as_ref().map_or(0, |r| r.byte_count),
                    modified: record.and_then(|r| r.modified),
                    is_complete: mirror.has_text(&path),
                    path,
                }
            })
            .collect()
    }

    async fn resolve(&self, path: &str, choice: ConflictChoice) -> Result<()> {
        let Some(clashes) = &self.inner.clashes else { return Ok(()) };
        let Some(other) = clashes.other(path) else { return Ok(()) };
        match choice {
            ConflictChoice::Theirs => {
                let (mut data, mut revision) = (other.data.clone(), other.revision.clone());
                if data.is_empty() {
                    let fetched = match self.reconnect().await {
                        Some(dav) => dav.get_data(&self.url_for_path(path)).await.ok(),
                        None => None,
                    };
                    let fetched = fetched.ok_or_else(|| JournalStoreError::Unreachable {
                        reason: "The stored version of this note has never been read, so there is nothing to keep. \
                                 Try again with a connection, or keep this device's version."
                            .to_owned(),
                    })?;
                    data = fetched.data;
                    revision = fetched.etag;
                }
                self.release(path);
                if let Some(mirror) = self.mirror() {
                    let _ = mirror.store(&data, path, revision.as_deref(), Some(Utc::now()));
                }
                if let Some(revision) = &revision {
                    self.remember_revision(revision, path);
                }
                let _ = clashes.resolve(path);
                return Ok(());
            }
            ConflictChoice::DeleteEverywhere => {
                self.delete_at(path).await;
                let _ = clashes.resolve(path);
                return Ok(());
            }
            ConflictChoice::Mine => {}
            ConflictChoice::Both => {
                if let (Some(mine), Some(theirs)) = (self.pending_text(path), other.text()) {
                    self.hold(text_comparison::both_versions(&mine, &theirs, "---").as_bytes(), path);
                }
            }
            ConflictChoice::Merged(text) => self.hold(text.as_bytes(), path),
        }
        let dav = self.reconnect().await.ok_or_else(unreachable)?;
        match self.send(path, other.revision.clone().map(EntryRevision).as_ref()).await {
            Ok(()) => {
                let _ = clashes.resolve(path);
                Ok(())
            }
            Err(JournalStoreError::Conflict { .. }) => {
                // Changed again on the server meanwhile: ask again.
                self.record_conflict(path, &dav).await;
                Err(JournalStoreError::Conflict { expected: None, actual: None })
            }
            Err(error) => Err(error),
        }
    }
}

#[async_trait]
impl OfflineAwareStore for WebDavBackend {
    async fn is_serving_from_a_copy(&self) -> bool {
        WebDavBackend::is_serving_from_a_copy(self)
    }
}

#[async_trait]
impl BackgroundSending for WebDavBackend {
    async fn set_sends_in_the_background(&self, on: bool) {
        self.state().sends_in_the_background = on;
    }

    async fn send_waiting(&self) {
        self.send_behind();
        let task = self.state().sender.clone();
        if let Some(task) = task {
            task.await;
        }
    }

    async fn is_sending(&self) -> bool {
        self.state().sender.is_some()
    }

    async fn waiting_changes(&self) -> Vec<WaitingChange> {
        let outbox = self.inner.outbox.as_ref();
        let held = outbox.map(|o| o.paths()).unwrap_or_else(|| self.unsent_paths());
        let mut changes: Vec<WaitingChange> = held
            .into_iter()
            .map(|path| WaitingChange {
                kind: WaitingKind::Write,
                byte_count: outbox.and_then(|o| o.byte_count_for(&path)).or_else(|| self.pending_data(&path).map(|d| d.len() as u64)),
                since: outbox.and_then(|o| o.held_since(&path)),
                path,
            })
            .collect();
        let mut deletions = self.inner.tombstones.as_ref().map(|t| t.paths()).unwrap_or_default();
        deletions.sort();
        changes.extend(deletions.into_iter().map(|path| WaitingChange { path, kind: WaitingKind::Deletion, byte_count: None, since: None }));
        let mut decisions = self.answerable_clashes();
        decisions.sort();
        changes.extend(decisions.into_iter().map(|path| WaitingChange {
            since: self.inner.clashes.as_ref().and_then(|c| c.other(&path)).map(|o| o.noticed_at),
            path,
            kind: WaitingKind::Decision,
            byte_count: None,
        }));
        changes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn freshness_prefers_etags_then_sizes_then_dates() {
        let when = Utc.with_ymd_and_hms(2026, 9, 9, 10, 0, 0).unwrap();
        let record = MirrorRecord { revision: Some("a".into()), modified: Some(when), byte_count: 10 };
        let listed = |etag: Option<&str>, size: Option<u64>| DavResource {
            href: "/x.md".into(),
            etag: etag.map(str::to_owned),
            content_length: size,
            last_modified: Some(when),
            ..DavResource::default()
        };
        assert!(!is_behind(Some(&record), true, &listed(Some("a"), Some(99))));
        assert!(is_behind(Some(&record), true, &listed(Some("b"), Some(10))));
        assert!(is_behind(Some(&record), false, &listed(Some("a"), Some(10))));
        let untagged = MirrorRecord { revision: None, ..record.clone() };
        assert!(is_behind(Some(&untagged), true, &listed(None, Some(11))));
        assert!(!is_behind(Some(&untagged), true, &listed(None, Some(10))));
        assert!(is_behind(None, true, &listed(None, Some(10))));
    }
}
