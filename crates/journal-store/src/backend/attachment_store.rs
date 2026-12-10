//! Pictures and files kept beside a journal's notes.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use url::Url;

use super::{JournalStoreError, Result};
use crate::model::CalendarDate;
use crate::text::util::{deleting_path_extension, path_extension, prefix_chars};
use crate::text::SubpageNaming;

/// The note an attachment belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum AttachmentOwner {
    /// A day.
    Day(CalendarDate),
    /// A page, by title.
    Page(String),
}

impl AttachmentOwner {
    /// The owner's day; today for a page (where a dated name is wanted).
    pub fn date(&self) -> CalendarDate {
        match self {
            Self::Day(date) => *date,
            Self::Page(_) => CalendarDate::today(),
        }
    }

    /// The prefix of a resource kept beside its note: the date or the title.
    pub fn prefix(&self) -> String {
        match self {
            Self::Day(date) => date.iso8601(),
            Self::Page(title) => title.clone(),
        }
    }
}

/// A backend that keeps attachments.
#[async_trait]
pub trait AttachmentStore: Send + Sync {
    /// Stores `data` for a day under a name made from `preferred_name`.
    async fn store(&self, data: &[u8], preferred_name: &str, date: CalendarDate) -> Result<AttachmentReference>;

    /// The bytes at a Markdown path, if there is a file there.
    async fn attachment(&self, markdown_path: &str) -> Result<Option<Vec<u8>>>;

    /// A URL the file at a Markdown path can be opened from directly, where
    /// the backend has one (a local file).
    async fn attachment_url(&self, _markdown_path: &str) -> Option<Url> {
        None
    }

    /// Every stored attachment.
    async fn stored_attachments(&self) -> Result<Vec<StoredAttachment>> {
        Ok(Vec::new())
    }

    /// Removes the file at a Markdown path.
    async fn remove_attachment(&self, _markdown_path: &str) -> Result<()> {
        Err(JournalStoreError::Unsupported("deleting attachments".to_owned()))
    }

    /// Replaces the file at a Markdown path.
    async fn replace_attachment(&self, _markdown_path: &str, _data: &[u8]) -> Result<()> {
        Err(JournalStoreError::Unsupported("replacing attachments".to_owned()))
    }

    /// Stores `data` for any owner. The default stores it under the owner's
    /// day.
    async fn store_for(&self, data: &[u8], preferred_name: &str, owner: &AttachmentOwner) -> Result<AttachmentReference> {
        self.store(data, preferred_name, owner.date()).await
    }

    /// Writes `data` at exactly `markdown_path` (moving a resource).
    async fn write_attachment(&self, _data: &[u8], _markdown_path: &str) -> Result<()> {
        Err(JournalStoreError::Unsupported("moving resources".to_owned()))
    }
}

/// An attachment as a list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAttachment {
    /// Its path as Markdown writes it.
    pub markdown_path: String,
    /// Its size, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_count: Option<u64>,
    /// When it was changed, if known.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::swift_json::reference_date::option")]
    pub modified_at: Option<DateTime<Utc>>,
}

impl StoredAttachment {
    /// An attachment at `markdown_path`.
    pub fn new(markdown_path: impl Into<String>) -> Self {
        Self { markdown_path: markdown_path.into(), byte_count: None, modified_at: None }
    }

    /// Its file name.
    pub fn name(&self) -> &str {
        self.markdown_path.rsplit('/').next().unwrap_or(&self.markdown_path)
    }
}

/// Where a stored attachment went.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AttachmentReference {
    /// The path to write into the Markdown.
    pub markdown_path: String,
    /// The file name it was stored under.
    pub stored_name: String,
    /// Its size.
    pub byte_count: u64,
}

/// How attachment files are named.
pub mod attachment_naming {
    use super::*;

    /// Keeps letters, digits, `.`, `-` and `_` (ASCII), turns everything else
    /// into `-`, collapses runs of separators, and drops leading ones.
    pub fn sanitise(name: &str) -> String {
        let mut collapsed = String::new();
        let mut last_was_separator = false;
        for c in name.chars() {
            let c = if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '-' };
            if c == '-' || c == '.' {
                if !last_was_separator {
                    collapsed.push(c);
                }
                last_was_separator = true;
            } else {
                collapsed.push(c);
                last_was_separator = false;
            }
        }
        collapsed.trim_start_matches(['.', '-']).to_owned()
    }

    /// The name of a resource kept beside its note:
    /// `<date or title>___<name>.<ext>`, numbered if `taken`.
    pub fn beside_name(preferred_name: &str, owner: &AttachmentOwner, taken: impl Fn(&str) -> bool) -> String {
        let safe = sanitise(preferred_name);
        let mut base = deleting_path_extension(&safe).to_owned();
        let mut ext = path_extension(&safe).to_lowercase();
        if ext.is_empty() {
            ext = "dat".to_owned();
        }
        if base.is_empty() {
            base = "file".to_owned();
        }
        let base = prefix_chars(&base, 60);
        let prefix = owner.prefix().replace('/', "-");
        let separator = SubpageNaming::SEPARATOR;
        let mut candidate = format!("{prefix}{separator}{base}.{ext}");
        let mut number = 2;
        while taken(&candidate) {
            candidate = format!("{prefix}{separator}{base}-{number}.{ext}");
            number += 1;
        }
        candidate
    }

    /// The name a stored file was given before storing: without a beside
    /// prefix and without a dated random stem.
    pub fn original_name(stored: &str) -> String {
        let mut name = match stored.rfind(SubpageNaming::SEPARATOR) {
            Some(index) => &stored[index + SubpageNaming::SEPARATOR.len()..],
            None => stored,
        };
        static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
        let regex = PATTERN.get_or_init(|| regex::Regex::new(r"^\d{4}-\d{2}-\d{2}-[0-9a-f]{4}-").expect("valid pattern"));
        if let Some(found) = regex.find(name) {
            if found.end() < name.len() {
                name = &name[found.end()..];
            }
        }
        name.to_owned()
    }

    /// The name of a resource in the resources folder:
    /// `<date>-<4 hex>-<name>.<ext>`.
    pub fn filename(preferred_name: &str, date: CalendarDate, random: impl FnOnce() -> u16) -> String {
        let safe = sanitise(preferred_name);
        let base = deleting_path_extension(&safe);
        let mut ext = path_extension(&safe).to_lowercase();
        if ext.is_empty() {
            ext = "dat".to_owned();
        }
        let stem = if base.is_empty() { "image" } else { prefix_chars(base, 40) };
        format!("{}-{:04x}-{stem}.{ext}", date.iso8601(), random())
    }

    /// A random number for [`filename`].
    pub fn random_suffix() -> u16 {
        let bytes = uuid::Uuid::new_v4().into_bytes();
        u16::from_le_bytes([bytes[0], bytes[1]])
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn names() {
            assert_eq!(sanitise("..My Photo (1).JPG"), "My-Photo-1-JPG");
            assert_eq!(filename("My Photo.JPG", CalendarDate::new(2026, 1, 2), || 0xab), "2026-01-02-00ab-My-Photo.jpg");
            let owner = AttachmentOwner::Day(CalendarDate::new(2026, 1, 2));
            let name = beside_name("a.png", &owner, |n| n == "2026-01-02___a.png");
            assert_eq!(name, "2026-01-02___a-2.png");
            assert_eq!(original_name("2026-01-02-00ab-photo.jpg"), "photo.jpg");
            assert_eq!(original_name("Page___a.png"), "a.png");
        }
    }
}
