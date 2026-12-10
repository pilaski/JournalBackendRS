//! Day-to-day links: `[[2026-09-09]]`.

use std::ops::Range;

use crate::model::{CalendarDate, EntryId};
use crate::text::JournalLink;

/// A `[[yyyy-MM-dd]]` link in an entry's text.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EntryLink {
    /// The day linked to.
    pub date: CalendarDate,
    /// The byte range of the whole link, brackets included.
    pub range: Range<usize>,
}

impl EntryLink {
    /// The entry id of the day linked to, under the flat dated layout.
    pub fn entry_id(&self) -> EntryId {
        EntryId::new(self.date.iso8601())
    }

    /// Every `[[yyyy-MM-dd]]` link in `markdown`, in order. A link does not
    /// span lines, and brackets around anything but a strict ISO date are not
    /// a day link.
    pub fn links(markdown: &str) -> Vec<EntryLink> {
        let bytes = markdown.as_bytes();
        let mut found = Vec::new();
        let mut index = 0;
        while index + 3 < bytes.len() {
            if bytes[index] != b'[' || bytes[index + 1] != b'[' {
                index += 1;
                continue;
            }
            let content_start = index + 2;
            let Some(content_end) = closing_brackets(bytes, content_start) else {
                index += 1;
                continue;
            };
            let text = String::from_utf8_lossy(&bytes[content_start..content_end]);
            if let Some(date) = CalendarDate::parse_iso8601(&text) {
                found.push(EntryLink { date, range: index..content_end + 2 });
            }
            index = content_end + 2;
        }
        found
    }

    /// The days `markdown` links to: `[[date]]` links first, then journal
    /// links that point within this journal.
    pub fn dates(markdown: &str) -> Vec<CalendarDate> {
        let mut dates: Vec<CalendarDate> = Self::links(markdown).into_iter().map(|l| l.date).collect();
        dates.extend(
            JournalLink::links(markdown)
                .into_iter()
                .filter(JournalLink::is_within_this_journal)
                .map(|l| l.date),
        );
        dates
    }
}

/// The index of the `]]` that closes a link opened before `start`, or `None`
/// if a line break comes first.
fn closing_brackets(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index + 1 < bytes.len() {
        if bytes[index] == b']' && bytes[index + 1] == b']' {
            return Some(index);
        }
        if bytes[index] == b'\n' {
            return None;
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_day_links() {
        let links = EntryLink::links("see [[2026-09-09]] and [[nope]] and [[2026-01-02]]");
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].date, CalendarDate::new(2026, 9, 9));
        assert_eq!(links[0].range, 4..18);
    }

    #[test]
    fn links_do_not_span_lines() {
        assert!(EntryLink::links("[[2026-09-\n09]]").is_empty());
    }
}
