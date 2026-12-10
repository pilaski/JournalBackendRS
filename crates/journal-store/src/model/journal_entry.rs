//! One day's writing, and the list row's worth of it.

use chrono::{DateTime, Utc};

use super::{CalendarDate, EntryId, EntryRevision};
use crate::text::TimedEntries;

/// One day's writing: the whole Markdown file, and what the backend knows
/// about it.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalEntry {
    /// The backend's stable name for the entry.
    pub id: EntryId,
    /// The day this entry belongs to.
    pub date: CalendarDate,
    /// The Markdown source, in full. Entries are one file each and a day of
    /// writing is small, so there is no partial or streaming read.
    pub text: String,
    /// What the backend knows about the stored file.
    pub metadata: EntryMetadata,
}

/// What a backend can say about an entry without being asked about its
/// content.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct EntryMetadata {
    /// The revision to quote back on the next write. `None` where a backend
    /// does not track revisions, which means writes to it cannot be checked.
    pub revision: Option<EntryRevision>,
    /// When the entry was last written, as the backend understands it.
    pub modified_at: Option<DateTime<Utc>>,
    /// The size of the stored source in bytes, where the backend knows it
    /// without fetching the content.
    pub byte_count: Option<u64>,
    /// How far this entry has got beyond this device.
    ///
    /// Distinct from "was the write accepted", which is what a returned
    /// `EntryMetadata` already means. In Git the two come apart: a commit
    /// succeeds and the push behind it fails.
    pub publish_state: PublishState,
}

/// How far a write has travelled.
///
/// For every backend built so far the answer is
/// [`NotApplicable`](PublishState::NotApplicable): writing to a local folder
/// *is* publishing to it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum PublishState {
    /// This backend has no publish step. Durable is published.
    #[default]
    NotApplicable,
    /// Durable locally, not yet published.
    Pending,
    /// As far along as this backend goes.
    Published,
    /// Durable locally; publishing failed, with a reason worth showing.
    ///
    /// Not an error returned from `write`, because the write itself succeeded
    /// and the user's text is safe.
    Failed(String),
}

impl PublishState {
    /// Whether the user should be told there is something outstanding.
    pub fn is_outstanding(&self) -> bool {
        matches!(self, Self::Pending | Self::Failed(_))
    }
}

/// A list row's worth of an entry.
///
/// Separate from [`JournalEntry`] because listing and reading are the same
/// cost only on a local disk. A backend that would need one request per entry
/// to fill in `title` and `excerpt` is expected to leave them `None` rather
/// than make a hundred of them.
#[derive(Clone, Debug, PartialEq)]
pub struct EntrySummary {
    /// The backend's stable name for the entry.
    pub id: EntryId,
    /// The day the entry belongs to.
    pub date: CalendarDate,
    /// The entry's first heading, where the backend was able to look.
    pub title: Option<String>,
    /// A short run of the entry's prose, where the backend was able to look.
    pub excerpt: Option<String>,
    /// The hashtags in the entry, without their leading `#`. Empty where a
    /// backend declines to look.
    pub tags: Vec<String>,
    /// The days this entry links to, in the order written. Carried on the
    /// summary so that backlinks are a question about the list the app already
    /// holds.
    pub linked_dates: Vec<CalendarDate>,
    /// What the backend knows about the stored file.
    pub metadata: EntryMetadata,
    /// The entry read as several, where its file is kept as timed entries.
    ///
    /// `None` where nobody has looked yet; [`TimedEntries::empty`] is a file
    /// that was read and has none.
    pub timed_entries: Option<TimedEntries>,
}

impl EntrySummary {
    /// A summary with only the identity and the day filled in.
    pub fn new(id: EntryId, date: CalendarDate) -> Self {
        Self {
            id,
            date,
            title: None,
            excerpt: None,
            tags: Vec::new(),
            linked_dates: Vec::new(),
            metadata: EntryMetadata::default(),
            timed_entries: None,
        }
    }

    /// The same summary with `metadata` in place of the current one.
    pub fn with_metadata(mut self, metadata: EntryMetadata) -> Self {
        self.metadata = metadata;
        self
    }
}
