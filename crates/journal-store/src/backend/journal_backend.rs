//! The trait every storage backend implements.

use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::stream::BoxStream;

use super::{
    AttachmentStore, BackendCapabilities, BackendSettings, BackgroundSending, ForeignFileStore,
    JournalSettingsStore, OfflineAwareStore, PageStore, RepositoryStore, Result, SyncingStore,
};
use crate::model::{CalendarDate, EntryDigestCache, EntryId, EntryMetadata, EntryRevision, EntrySummary, JournalEntry};
use crate::text::util::{contains_folded, eq_ignoring_case};

/// Somewhere a journal's entries live.
///
/// There is no file path among the signatures. The trait is shaped by the
/// backends that need the most from it rather than by a folder on a local
/// disk, which is why several things here are of no use to a folder:
///
/// - **Everything is async.** Listing a folder is a syscall; listing a WebDAV
///   collection is a round trip.
/// - **Writes quote a revision.** A folder synced by iCloud or Dropbox can be
///   changed underneath the app; a server can be changed by another device.
/// - **Listing and reading are separate.** Only on a local disk are they the
///   same cost.
///
/// Optional abilities -- pages, attachments, journal settings, sync -- are
/// separate traits. A backend that has one returns itself from the matching
/// `as_…` method, which is the Rust spelling of Swift's `backend as?
/// PageStore`.
///
/// Implementations take `&self` everywhere and keep their state behind
/// interior mutability, so one backend can be shared (`Arc<dyn
/// JournalBackend>`) by a library and its background tasks.
#[async_trait]
pub trait JournalBackend: Send + Sync {
    /// What this backend can do.
    fn capabilities(&self) -> BackendCapabilities;

    /// Gets ready for use: resolves folders, checks credentials, creates what
    /// is missing. Returns settings the backend corrected on the way (a
    /// refreshed bookmark, a relocated path) for the caller to persist.
    async fn open(&self) -> Result<OpenResult> {
        Ok(OpenResult::default())
    }

    /// Lets go of whatever `open` took hold of.
    async fn close(&self);

    /// Every entry, as list rows. A backend that would need a request per
    /// entry to fill in titles, excerpts and tags leaves them empty.
    async fn summaries(&self) -> Result<Vec<EntrySummary>>;

    /// [`summaries`](Self::summaries), with digests already known, so a
    /// backend that reads files can skip the ones that have not changed.
    async fn summaries_reusing(&self, _known: &EntryDigestCache) -> Result<Vec<EntrySummary>> {
        self.summaries().await
    }

    /// One entry, in full.
    async fn entry(&self, id: &EntryId) -> Result<JournalEntry>;

    /// The entry for `date`, if there is one.
    async fn entry_on(&self, date: CalendarDate) -> Result<Option<JournalEntry>>;

    /// Creates the entry for `date`. Fails with
    /// [`EntryAlreadyExists`](super::JournalStoreError::EntryAlreadyExists)
    /// rather than overwrite one.
    async fn create(&self, date: CalendarDate, text: &str) -> Result<JournalEntry>;

    /// Replaces an entry's text, if its revision is still `expecting`.
    ///
    /// A `Draft` write may be held back and coalesced (the editor saves while
    /// typing); a `Commit` write is the user being done, and should reach
    /// storage before the call returns.
    async fn write(
        &self,
        text: &str,
        id: &EntryId,
        expecting: Option<&EntryRevision>,
        intent: SaveIntent,
    ) -> Result<EntryMetadata>;

    /// Pushes out anything held back by draft writes.
    async fn flush(&self) -> Result<()> {
        Ok(())
    }

    /// Deletes an entry.
    async fn delete(&self, id: &EntryId) -> Result<()>;

    /// Changes made elsewhere, as they are noticed. The default never yields.
    async fn changes(&self) -> BoxStream<'static, BackendChange> {
        Box::pin(futures::stream::empty())
    }

    /// The entries matching `query`. The default filters
    /// [`summaries`](Self::summaries).
    async fn search(&self, query: &EntryQuery) -> Result<Vec<EntrySummary>> {
        let all = self.summaries().await?;
        if query.is_empty() {
            return Ok(all);
        }
        Ok(all.into_iter().filter(|s| query.matches(s)).collect())
    }

    /// This backend as a store of journal settings, if it is one.
    fn as_journal_settings_store(&self) -> Option<&dyn JournalSettingsStore> {
        None
    }

    /// This backend as a store of a repository manifest, if it is one.
    fn as_repository_store(&self) -> Option<&dyn RepositoryStore> {
        None
    }

    /// This backend as a store of pages, if it is one.
    fn as_page_store(&self) -> Option<&dyn PageStore> {
        None
    }

    /// This backend as a store of attachments, if it is one.
    fn as_attachment_store(&self) -> Option<&dyn AttachmentStore> {
        None
    }

    /// This backend as a lister of files that are not entries, if it is one.
    fn as_foreign_file_store(&self) -> Option<&dyn ForeignFileStore> {
        None
    }

    /// This backend as one that syncs a local copy, if it is one.
    fn as_syncing_store(&self) -> Option<&dyn SyncingStore> {
        None
    }

    /// This backend as one that can serve from a local copy, if it is one.
    fn as_offline_aware(&self) -> Option<&dyn OfflineAwareStore> {
        None
    }

    /// This backend as one that sends changes in the background, if it is
    /// one.
    fn as_background_sending(&self) -> Option<&dyn BackgroundSending> {
        None
    }
}

/// What opening a backend found worth reporting.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenResult {
    /// Settings the backend corrected while opening, to be saved.
    pub updated_settings: Option<BackendSettings>,
    /// Capabilities that turned out different from the declared ones.
    pub capabilities: Option<BackendCapabilities>,
}

/// Why a write is happening.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SaveIntent {
    /// The editor saving while typing; may be held back.
    Draft,
    /// The user is done; should reach storage now.
    Commit,
}

/// A change made elsewhere.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BackendChange {
    /// An entry's content changed.
    EntryChanged(EntryId),
    /// An entry went away.
    EntryRemoved(EntryId),
    /// Too much changed to say; list again.
    ListInvalidated,
}

/// A search: words and/or tags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EntryQuery {
    /// Words to find, case- and diacritic-insensitively. A leading `#` also
    /// matches a tag of that name.
    pub text: String,
    /// Tags the entry must all have (exact, case-sensitive).
    pub tags: BTreeSet<String>,
}

impl EntryQuery {
    /// A query for `text`.
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), tags: BTreeSet::new() }
    }

    /// Whether the query asks for nothing.
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.tags.is_empty()
    }

    /// Whether a summary matches: it has every tag, and the text is in its
    /// date, title, excerpt, tags or timed notes.
    pub fn matches(&self, summary: &EntrySummary) -> bool {
        if !self.has_tags(summary) {
            return false;
        }
        let needle = self.text.trim();
        if needle.is_empty() {
            return true;
        }
        if let Some(wanted) = needle.strip_prefix('#') {
            if !wanted.is_empty() && summary.tags.iter().any(|t| eq_ignoring_case(t, wanted)) {
                return true;
            }
        }
        let mut haystacks: Vec<&str> = vec![];
        let date = summary.date.iso8601();
        haystacks.push(&date);
        haystacks.extend(summary.title.as_deref());
        haystacks.extend(summary.excerpt.as_deref());
        haystacks.extend(summary.tags.iter().map(String::as_str));
        if let Some(timed) = &summary.timed_entries {
            for entry in &timed.entries {
                haystacks.push(&entry.title);
                haystacks.push(&entry.body);
            }
        }
        haystacks.iter().any(|h| contains_folded(h, needle))
    }

    /// The candidates that have every tag, for a backend that searched the
    /// words itself.
    pub fn narrowed(&self, candidates: Vec<EntrySummary>) -> Vec<EntrySummary> {
        candidates.into_iter().filter(|s| self.has_tags(s)).collect()
    }

    fn has_tags(&self, summary: &EntrySummary) -> bool {
        self.tags.iter().all(|t| summary.tags.contains(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_matches_text_and_tags() {
        let mut summary = EntrySummary::new(EntryId::new("2026-01-02"), CalendarDate::new(2026, 1, 2));
        summary.title = Some("Café day".into());
        summary.tags = vec!["Work".into()];
        assert!(EntryQuery::text("cafe").matches(&summary));
        assert!(EntryQuery::text("#work").matches(&summary));
        assert!(EntryQuery::text("2026-01").matches(&summary));
        assert!(!EntryQuery::text("tea").matches(&summary));
        let mut tagged = EntryQuery::default();
        tagged.tags.insert("Work".into());
        assert!(tagged.matches(&summary));
        tagged.tags.insert("home".into());
        assert!(!tagged.matches(&summary));
    }
}
