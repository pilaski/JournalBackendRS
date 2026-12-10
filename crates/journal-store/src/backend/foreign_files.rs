//! Files in a journal's folder that are not entries, and adopting them.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::Result;
use crate::model::CalendarDate;

/// A file in the journal's folder that is not an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ForeignFile {
    /// Its file name.
    pub name: String,
    /// Its size, if known.
    pub byte_count: Option<u64>,
    /// When it was last changed, if known.
    pub modified_at: Option<DateTime<Utc>>,
}

impl ForeignFile {
    /// A file named `name`.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), byte_count: None, modified_at: None }
    }
}

/// A backend that can list files that are not entries.
#[async_trait]
pub trait ForeignFileStore: Send + Sync {
    /// The text-like files in the journal's folder that are not entries.
    async fn foreign_files(&self) -> Result<Vec<ForeignFile>>;
    /// A file's text, or `None` if it is not UTF-8.
    async fn foreign_file_text(&self, file: &ForeignFile) -> Result<Option<String>>;
    /// Removes a file (after it was adopted as an entry).
    async fn remove_foreign_file(&self, file: &ForeignFile) -> Result<()>;
}

/// Turning a stray text file into a day entry.
pub mod entry_adoption {
    use super::*;

    /// What adopting a file would do.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Proposal {
        /// The file.
        pub file: ForeignFile,
        /// The day it would become.
        pub date: CalendarDate,
        /// The entry text it would become.
        pub text: String,
        /// Whether that day already has an entry.
        pub day_is_taken: bool,
    }

    /// The extensions of files worth offering.
    pub const TEXT_EXTENSIONS: [&str; 5] = ["md", "markdown", "txt", "text", "mdown"];

    /// Whether a file name looks like a text file.
    pub fn looks_like_text(name: &str) -> bool {
        if name.starts_with('.') {
            return false;
        }
        name.rfind('.').is_some_and(|dot| TEXT_EXTENSIONS.contains(&name[dot + 1..].to_lowercase().as_str()))
    }

    /// The day a file should become: a date in its name, else the day it was
    /// changed (in `zone`), else today.
    pub fn proposed_date<Tz: chrono::TimeZone>(file: &ForeignFile, zone: &Tz, now: DateTime<Utc>) -> CalendarDate {
        if let Some(found) = date_in_name(&file.name) {
            return found;
        }
        CalendarDate::in_zone(file.modified_at.unwrap_or(now), zone)
    }

    /// The first `yyyy-MM-dd` or `yyyyMMdd` in a name.
    pub fn date_in_name(name: &str) -> Option<CalendarDate> {
        let chars: Vec<char> = name.chars().collect();
        let mut index = 0;
        while index < chars.len() {
            if !chars[index].is_numeric() {
                index += 1;
                continue;
            }
            if index + 10 <= chars.len() {
                let slice: String = chars[index..index + 10].iter().collect();
                if let Some(date) = CalendarDate::parse_iso8601(&slice) {
                    return Some(date);
                }
            }
            if index + 8 <= chars.len() {
                let slice: String = chars[index..index + 8].iter().collect();
                if slice.chars().all(|c| c.is_ascii_digit()) {
                    let iso = format!("{}-{}-{}", &slice[..4], &slice[4..6], &slice[6..]);
                    if let Some(date) = CalendarDate::parse_iso8601(&iso) {
                        return Some(date);
                    }
                }
            }
            while index < chars.len() && chars[index].is_numeric() {
                index += 1;
            }
        }
        None
    }

    /// A file's text as the entry for `date`: under a date heading, unless it
    /// already starts with one.
    pub fn converted(text: &str, date: CalendarDate) -> String {
        let heading = format!("# {}", date.iso8601());
        let body = text.trim();
        if body.is_empty() {
            return format!("{heading}\n\n");
        }
        let first_line = crate::text::util::trim_spaces(body.split('\n').next().unwrap_or(""));
        if first_line == heading {
            return format!("{body}\n");
        }
        format!("{heading}\n\n{body}\n")
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_dates_in_names() {
            assert_eq!(date_in_name("notes 20260102.txt"), Some(CalendarDate::new(2026, 1, 2)));
            assert_eq!(date_in_name("2026-03-04 trip.md"), Some(CalendarDate::new(2026, 3, 4)));
            assert_eq!(date_in_name("v12.txt"), None);
            assert!(looks_like_text("a.TXT") && !looks_like_text(".a.txt"));
            assert_eq!(converted("hello", CalendarDate::new(2026, 1, 2)), "# 2026-01-02\n\nhello\n");
        }
    }
}
