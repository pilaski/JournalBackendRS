//! Handing entries to the operating system's search.
//!
//! The Swift app indexes entries in Spotlight through Core Spotlight. That
//! index is Apple-only, so this crate keeps the platform-neutral part -- the
//! user's setting, what each entry contributes, and the reconciliation loop --
//! behind the [`EntryIndex`] trait. An embedding app plugs in an index:
//! `journal-store-tantivy` (a full-text index of its own, on every
//! platform), Spotlight on Apple platforms, or nothing ([`NoEntryIndex`]).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::backend::Result;
use crate::model::{CalendarDate, EntrySummary};

/// How much of the journal the system's search may see.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SystemIndexing {
    /// Nothing.
    #[default]
    Off,
    /// Dates and headings.
    TitlesOnly,
    /// Everything written.
    FullText,
}

/// One entry, as handed to the system's index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexPayload {
    /// A stable identifier: `entry:<date>`.
    pub identifier: String,
    /// The app's domain, for removing everything at once.
    pub domain: String,
    /// The title shown in results.
    pub title: String,
    /// The text, for full-text indexing.
    pub body: Option<String>,
    /// Keywords (tags), for full-text indexing.
    pub keywords: Vec<String>,
    /// The day, as an instant (local midnight).
    pub date: Option<DateTime<Utc>>,
}

impl SystemIndexing {
    /// The domain every payload is in.
    pub const DOMAIN: &'static str = "de.pilaski.simplemarkdownjournal.entries";

    /// Whether anything is indexed.
    pub fn indexes_anything(&self) -> bool {
        *self != Self::Off
    }

    /// Whether the text is indexed.
    pub fn includes_body(&self) -> bool {
        *self == Self::FullText
    }

    /// The setting's name.
    pub fn title(&self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::TitlesOnly => "Dates and Headings",
            Self::FullText => "Full Text",
        }
    }

    /// What the setting means, for people.
    pub fn explanation(&self) -> &'static str {
        match self {
            Self::Off => "Nothing about your journal is given to the system. Searching inside the app still works.",
            Self::TitlesOnly => {
                "System search can find the day and its heading, but not what you wrote. Entries without a heading show only their date."
            }
            Self::FullText => "System search can find any word you have written, and shows the surrounding text in its results.",
        }
    }

    /// The identifier of the entry for `date`.
    pub fn identifier(date: CalendarDate) -> String {
        format!("entry:{}", date.iso8601())
    }

    /// The day an identifier names.
    pub fn date_for_identifier(identifier: &str) -> Option<CalendarDate> {
        CalendarDate::parse_iso8601(identifier.strip_prefix("entry:")?)
    }

    /// What `summary` contributes under this setting (`None` when off).
    pub fn payload(&self, summary: &EntrySummary, text: Option<&str>) -> Option<IndexPayload> {
        if !self.indexes_anything() {
            return None;
        }
        let day = summary.date.iso8601();
        let title = match summary.title.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            Some(heading) => format!("{day} — {heading}"),
            None => day,
        };
        Some(IndexPayload {
            identifier: Self::identifier(summary.date),
            domain: Self::DOMAIN.to_owned(),
            title,
            body: if self.includes_body() { text.map(str::to_owned).or_else(|| summary.excerpt.clone()) } else { None },
            keywords: if self.includes_body() { summary.tags.clone() } else { Vec::new() },
            date: summary.date.start_of_day(&chrono::Local).map(|d| d.with_timezone(&Utc)),
        })
    }

    /// Whether going from this setting to `new` must empty the index first:
    /// whenever less may be seen than before.
    pub fn requires_purge(&self, new: SystemIndexing) -> bool {
        match (self, new) {
            (Self::Off, _) => false,
            (_, Self::Off) => true,
            (Self::FullText, Self::TitlesOnly) => true,
            _ => false,
        }
    }
}

/// The system's search index.
#[async_trait]
pub trait EntryIndex: Send + Sync {
    /// Adds or replaces entries.
    async fn index(&self, payloads: Vec<IndexPayload>) -> Result<()>;
    /// Removes entries by identifier.
    async fn remove(&self, identifiers: Vec<String>) -> Result<()>;
    /// Removes everything this app indexed.
    async fn remove_all(&self) -> Result<()>;
    /// The days matching `text`, or `None` if the index cannot search.
    async fn search(&self, text: &str) -> Result<Option<Vec<CalendarDate>>>;
}

/// A shared index is an index, so one can be handed around as
/// `Arc<dyn EntryIndex>`.
#[async_trait]
impl<T: EntryIndex + ?Sized> EntryIndex for std::sync::Arc<T> {
    async fn index(&self, payloads: Vec<IndexPayload>) -> Result<()> {
        (**self).index(payloads).await
    }
    async fn remove(&self, identifiers: Vec<String>) -> Result<()> {
        (**self).remove(identifiers).await
    }
    async fn remove_all(&self) -> Result<()> {
        (**self).remove_all().await
    }
    async fn search(&self, text: &str) -> Result<Option<Vec<CalendarDate>>> {
        (**self).search(text).await
    }
}

/// An index that keeps nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoEntryIndex;

#[async_trait]
impl EntryIndex for NoEntryIndex {
    async fn index(&self, _payloads: Vec<IndexPayload>) -> Result<()> {
        Ok(())
    }
    async fn remove(&self, _identifiers: Vec<String>) -> Result<()> {
        Ok(())
    }
    async fn remove_all(&self) -> Result<()> {
        Ok(())
    }
    async fn search(&self, _text: &str) -> Result<Option<Vec<CalendarDate>>> {
        Ok(None)
    }
}

/// Keeps the system index in step with the journal and the setting.
pub struct IndexCoordinator<I: EntryIndex> {
    index: I,
}

impl<I: EntryIndex> IndexCoordinator<I> {
    /// Payloads sent per call.
    pub const BATCH_SIZE: usize = 32;

    /// A coordinator for `index`.
    pub fn new(index: I) -> Self {
        Self { index }
    }

    /// Brings the index in line with `setting` (purging first if it now shows
    /// less than `previous`), indexing every summary. `body` supplies an
    /// entry's text for full-text indexing. Returns how many were indexed.
    pub async fn reconcile<F, Fut>(
        &self,
        setting: SystemIndexing,
        previous: SystemIndexing,
        summaries: &[EntrySummary],
        body: F,
    ) -> Result<usize>
    where
        F: Fn(CalendarDate) -> Fut,
        Fut: std::future::Future<Output = Result<Option<String>>>,
    {
        if previous.requires_purge(setting) {
            self.index.remove_all().await?;
        }
        if !setting.indexes_anything() {
            return Ok(0);
        }
        let mut indexed = 0;
        let mut batch = Vec::with_capacity(Self::BATCH_SIZE);
        for summary in summaries {
            let text = if setting.includes_body() { body(summary.date).await? } else { None };
            if let Some(payload) = setting.payload(summary, text.as_deref()) {
                batch.push(payload);
            }
            if batch.len() >= Self::BATCH_SIZE {
                indexed += batch.len();
                self.index.index(std::mem::take(&mut batch)).await?;
            }
        }
        if !batch.is_empty() {
            indexed += batch.len();
            self.index.index(batch).await?;
        }
        Ok(indexed)
    }

    /// Re-indexes one entry.
    pub async fn update(&self, summary: &EntrySummary, text: Option<&str>, setting: SystemIndexing) -> Result<()> {
        match setting.payload(summary, text) {
            Some(payload) => self.index.index(vec![payload]).await,
            None => Ok(()),
        }
    }

    /// Removes one day.
    pub async fn remove(&self, date: CalendarDate) -> Result<()> {
        self.index.remove(vec![SystemIndexing::identifier(date)]).await
    }

    /// Removes everything.
    pub async fn purge(&self) -> Result<()> {
        self.index.remove_all().await
    }

    /// Searches the index, if the setting allows.
    pub async fn search(&self, text: &str, setting: SystemIndexing) -> Result<Option<Vec<CalendarDate>>> {
        if !setting.indexes_anything() {
            return Ok(None);
        }
        self.index.search(text).await
    }
}
