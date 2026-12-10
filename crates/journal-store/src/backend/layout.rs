//! How entries map onto file paths.

use std::collections::BTreeSet;

use crate::model::{CalendarDate, EntryId};

/// How a backend lays out entries in its storage.
pub trait EntryLayout: Send + Sync {
    /// The path (as components, relative to the journal folder) of the entry
    /// for `date`.
    fn relative_path(&self, date: CalendarDate) -> Vec<String>;

    /// The day a relative path holds the entry for, or `None` if the path is
    /// not an entry.
    fn date_for_relative_path(&self, path: &[String]) -> Option<CalendarDate>;

    /// The entry id for `date`: its ISO date.
    fn entry_id(&self, date: CalendarDate) -> EntryId {
        EntryId::new(date.iso8601())
    }

    /// The day an entry id names.
    fn date_for_entry_id(&self, id: &EntryId) -> Option<CalendarDate> {
        CalendarDate::parse_iso8601(id.as_str())
    }
}

/// One file per day, named by its date: `2026-09-09.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatDatedLayout {
    /// The extension written for new entries.
    pub file_extension: String,
    /// The extensions a listing accepts (always including `file_extension`).
    /// `markdown` is included because folders written by other tools use it.
    pub recognised_extensions: BTreeSet<String>,
}

impl Default for FlatDatedLayout {
    fn default() -> Self {
        Self::new("md", ["md", "markdown"])
    }
}

impl FlatDatedLayout {
    /// A layout writing `file_extension` and recognising `recognised`.
    pub fn new<'a>(file_extension: &str, recognised: impl IntoIterator<Item = &'a str>) -> Self {
        let mut recognised_extensions: BTreeSet<String> = recognised.into_iter().map(str::to_owned).collect();
        recognised_extensions.insert(file_extension.to_owned());
        Self { file_extension: file_extension.to_owned(), recognised_extensions }
    }

    /// The day a single file name holds the entry for.
    pub fn date_for_name(&self, name: &str) -> Option<CalendarDate> {
        let dot = name.rfind('.')?;
        let ext = name[dot + 1..].to_lowercase();
        if !self.recognised_extensions.contains(&ext) {
            return None;
        }
        CalendarDate::parse_iso8601(&name[..dot])
    }
}

impl EntryLayout for FlatDatedLayout {
    fn relative_path(&self, date: CalendarDate) -> Vec<String> {
        vec![format!("{}.{}", date.iso8601(), self.file_extension)]
    }

    fn date_for_relative_path(&self, path: &[String]) -> Option<CalendarDate> {
        match path {
            [name] => self.date_for_name(name),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_entries() {
        let layout = FlatDatedLayout::default();
        assert_eq!(layout.date_for_name("2026-09-09.MD"), Some(CalendarDate::new(2026, 9, 9)));
        assert_eq!(layout.date_for_name("2026-09-09.markdown"), Some(CalendarDate::new(2026, 9, 9)));
        assert_eq!(layout.date_for_name("2026-09-09.txt"), None);
        assert_eq!(layout.relative_path(CalendarDate::new(2026, 1, 2)), vec!["2026-01-02.md"]);
    }
}
