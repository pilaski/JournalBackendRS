//! What a list row needs from an entry's text, computed once and kept.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{CalendarDate, EntryId, EntryRevision, EntrySummary};
use crate::text::{entry_tags, EntryLink, EntryPreview, TimedEntries};

/// Everything a list row shows that can only be known by reading the entry.
///
/// A backend may leave a summary's title, excerpt, tags and links empty
/// rather than make a round trip per entry -- the WebDAV one does. So the
/// reading happens once, afterwards, and the answer is kept: a value computed
/// from an entry's text, stamped with the revision it was computed from, so a
/// changed entry is recomputed and an unchanged one never is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryDigest {
    /// The revision of the text read, or `None` where the backend does not
    /// track revisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<EntryRevision>,
    /// The entry's first heading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The start of its prose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    /// Its tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// The days it links to.
    #[serde(default)]
    pub linked_dates: Vec<CalendarDate>,
    /// Its timed notes (previews). `None` only in a digest saved before timed
    /// notes existed, which is how such a digest is recognised and re-read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_entries: Option<TimedEntries>,
    /// Which reading of the file this is; raised when the way files are read
    /// changes, so old digests are read again once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_version: Option<u32>,
}

impl EntryDigest {
    /// The current way of reading a file. See the Swift history for what
    /// each step changed; 4 stamps digests with the revision of the text
    /// read rather than the listing's.
    pub const CURRENT_READING_VERSION: u32 = 4;

    /// A digest of an entry that could not be read, or has nothing to show:
    /// no preview, no timed notes (but *known* to have none, so it counts as
    /// current and is not read again until its revision moves).
    pub fn unreadable(revision: Option<EntryRevision>) -> Self {
        Self {
            revision,
            title: None,
            excerpt: None,
            tags: Vec::new(),
            linked_dates: Vec::new(),
            timed_entries: Some(TimedEntries::default()),
            reading_version: Some(Self::CURRENT_READING_VERSION),
        }
    }

    /// Reads an entry's text the way a backend that can afford to would: the
    /// same passes `LocalFolderBackend::summaries` makes, so a local journal
    /// and a remote one cannot show different things for the same file.
    pub fn from_text(text: &str, revision: Option<EntryRevision>) -> Self {
        let preview = EntryPreview::extract(text);
        Self {
            revision,
            title: preview.title,
            excerpt: preview.excerpt,
            tags: entry_tags::extract(text),
            linked_dates: EntryLink::dates(text),
            timed_entries: Some(TimedEntries::parse(text)),
            reading_version: Some(Self::CURRENT_READING_VERSION),
        }
    }

    /// Whether this digest still describes an entry at `revision` and has
    /// everything a row needs.
    pub fn is_current(&self, revision: Option<&EntryRevision>) -> bool {
        self.revision.as_ref() == revision
            && self.timed_entries.is_some()
            && self.reading_version == Some(Self::CURRENT_READING_VERSION)
    }

    /// The summary with this digest's fields filled in where the backend left
    /// them empty. Never overwrites what a backend supplied.
    pub fn applied(&self, summary: &EntrySummary) -> EntrySummary {
        let mut result = summary.clone();
        if result.title.is_none() {
            result.title = self.title.clone();
        }
        if result.excerpt.is_none() {
            result.excerpt = self.excerpt.clone();
        }
        if result.tags.is_empty() {
            result.tags = self.tags.clone();
        }
        if result.linked_dates.is_empty() {
            result.linked_dates = self.linked_dates.clone();
        }
        if result.timed_entries.is_none() {
            result.timed_entries = self.timed_entries.clone();
        }
        result
    }
}

/// The digests read so far for one journal, by entry id. Persisted so that
/// opening the app tomorrow does not download the whole journal again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryDigestCache {
    entries: BTreeMap<String, EntryDigest>,
}

impl EntryDigestCache {
    /// How many digests are kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether none are.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The digest for `id`.
    pub fn get(&self, id: &EntryId) -> Option<&EntryDigest> {
        self.entries.get(id.as_str())
    }

    /// Keeps (or with `None`, forgets) the digest for `id`.
    pub fn set(&mut self, id: &EntryId, digest: Option<EntryDigest>) {
        match digest {
            Some(digest) => {
                self.entries.insert(id.0.clone(), digest);
            }
            None => {
                self.entries.remove(id.as_str());
            }
        }
    }

    /// Whether this summary still needs reading.
    ///
    /// False once a digest has been taken at the summary's current revision
    /// -- including for an entry that turned out to have nothing to show,
    /// which would otherwise be re-read on every refresh forever.
    pub fn needs_reading(&self, summary: &EntrySummary) -> bool {
        if summary.title.is_some() || summary.excerpt.is_some() || !summary.tags.is_empty() || !summary.linked_dates.is_empty() {
            return false;
        }
        match self.entries.get(summary.id.as_str()) {
            Some(digest) => !digest.is_current(summary.metadata.revision.as_ref()),
            None => true,
        }
    }

    /// Drops digests for entries no longer listed.
    pub fn prune<'a>(&mut self, listed: impl IntoIterator<Item = &'a EntryId>) {
        let alive: HashSet<&str> = listed.into_iter().map(EntryId::as_str).collect();
        self.entries.retain(|k, _| alive.contains(k.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_reads_and_applies() {
        let digest = EntryDigest::from_text("# Day\nWith #tag and [[2026-01-01]].", Some(EntryRevision::new("r")));
        assert_eq!(digest.title.as_deref(), Some("Day"));
        assert_eq!(digest.tags, vec!["tag"]);
        assert_eq!(digest.linked_dates, vec![CalendarDate::new(2026, 1, 1)]);
        let summary = EntrySummary::new(EntryId::new("2026-01-02"), CalendarDate::new(2026, 1, 2));
        assert_eq!(digest.applied(&summary).title.as_deref(), Some("Day"));
    }

    #[test]
    fn cache_knows_what_needs_reading() {
        let id = EntryId::new("2026-01-02");
        let mut summary = EntrySummary::new(id.clone(), CalendarDate::new(2026, 1, 2));
        summary.metadata.revision = Some(EntryRevision::new("r1"));
        let mut cache = EntryDigestCache::default();
        assert!(cache.needs_reading(&summary));
        cache.set(&id, Some(EntryDigest::from_text("", Some(EntryRevision::new("r1")))));
        assert!(!cache.needs_reading(&summary));
        summary.metadata.revision = Some(EntryRevision::new("r2"));
        assert!(cache.needs_reading(&summary));
        cache.prune(std::iter::empty());
        assert!(cache.is_empty());
    }
}
