//! Links to a day, in this journal or another: `[text](Work:2026-09-09.md)`.

use std::ops::Range;

use super::util::{percent_decode_or_keep, trim_all};
use crate::model::{CalendarDate, EntryId};

/// A Markdown link whose destination is a day: `2026-09-09.md` in this
/// journal, or `Journal:2026-09-09.md` in the journal named before the colon.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct JournalLink {
    /// The journal named, percent-decoded; empty for this journal.
    pub journal: String,
    /// The day linked to.
    pub date: CalendarDate,
    /// The link's text.
    pub text: String,
    /// The byte range of the whole link in the text it was found in.
    pub range: Option<Range<usize>>,
}

impl JournalLink {
    /// Reads a link destination, or `None` if it does not name a day.
    pub fn from_destination(destination: &str, text: &str, range: Option<Range<usize>>) -> Option<Self> {
        let (journal, date) = parse(destination)?;
        Some(Self { journal, date, text: text.to_owned(), range })
    }

    /// The linked day's entry id.
    pub fn entry_id(&self) -> EntryId {
        EntryId::new(self.date.iso8601())
    }

    /// Whether the link points into the journal it is written in.
    pub fn is_within_this_journal(&self) -> bool {
        self.journal.is_empty()
    }

    /// Whether the link names `candidate`, ignoring case and whitespace.
    pub fn matches(&self, candidate: &str) -> bool {
        fold(&self.journal) == fold(candidate)
    }

    /// Every day link in `markdown`, in order. Image links (`![…](…)`) are not
    /// links, and a link does not span lines.
    pub fn links(markdown: &str) -> Vec<JournalLink> {
        let bytes = markdown.as_bytes();
        let mut found = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if bytes[index] != b'[' || (index > 0 && bytes[index - 1] == b'!') {
                index += 1;
                continue;
            }
            let parsed = next(b']', bytes, index + 1).and_then(|label_end| {
                if label_end + 1 < bytes.len() && bytes[label_end + 1] == b'(' {
                    next(b')', bytes, label_end + 2).map(|end| (label_end, end))
                } else {
                    None
                }
            });
            let Some((label_end, destination_end)) = parsed else {
                index += 1;
                continue;
            };
            let text = String::from_utf8_lossy(&bytes[index + 1..label_end]);
            let destination = String::from_utf8_lossy(&bytes[label_end + 2..destination_end]);
            match Self::from_destination(&destination, &text, Some(index..destination_end + 1)) {
                Some(link) => {
                    found.push(link);
                    index = destination_end + 1;
                }
                None => index += 1,
            }
        }
        found
    }
}

/// Splits a destination into journal name and day.
fn parse(destination: &str) -> Option<(String, CalendarDate)> {
    let trimmed = trim_all(destination);
    if trimmed.is_empty() {
        return None;
    }
    let (journal, file) = match trimmed.find(':') {
        Some(colon) => {
            let journal = &trimmed[..colon];
            if journal.is_empty() || journal.contains('/') {
                return None;
            }
            (journal, &trimmed[colon + 1..])
        }
        None => ("", trimmed),
    };
    let date = day(file)?;
    Some((percent_decode_or_keep(journal), date))
}

/// The day a file name (`2026-09-09.md`) names.
fn day(file: &str) -> Option<CalendarDate> {
    if file.contains('/') {
        return None;
    }
    let lower = file.to_lowercase();
    let name = [".md", ".markdown", ".txt"]
        .iter()
        .find(|suffix| lower.ends_with(*suffix))
        .map_or(file, |suffix| &file[..file.len() - suffix.len()]);
    CalendarDate::parse_iso8601(name)
}

/// Lowercased with whitespace removed.
fn fold(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect()
}

/// The index of the next `byte` from `start`, or `None` if a line break or
/// the end comes first.
fn next(byte: u8, bytes: &[u8], start: usize) -> Option<usize> {
    bytes[start.min(bytes.len())..]
        .iter()
        .position(|b| *b == byte || *b == b'\n')
        .map(|offset| start + offset)
        .filter(|i| bytes[*i] == byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_links_within_and_across_journals() {
        let links = JournalLink::links("[a](2026-01-02.md) [b](My%20Work:2026-03-04.md) ![c](2026-05-06.md)");
        assert_eq!(links.len(), 2);
        assert!(links[0].is_within_this_journal());
        assert_eq!(links[1].journal, "My Work");
        assert!(links[1].matches("my work"));
    }
}
