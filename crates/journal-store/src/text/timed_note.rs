//! One timed note cut out of its day, to be edited on its own.

use super::entry_text;
use super::timed_entries::TimedEntries;
use crate::model::{CalendarDate, EntryId, EntryMetadata, JournalEntry};

/// A timed note, cut out of the day file it lives in.
///
/// Editing a note means editing its slice of the day: the rest of the file
/// must come back byte for byte. The note therefore remembers the day it was
/// cut from and the byte range it occupied, so the edited text can be spliced
/// back in -- and, if the day changed meanwhile, found again by its heading.
#[derive(Clone, Debug, PartialEq)]
pub struct TimedNote {
    /// The day file's entry id.
    pub id: EntryId,
    /// The day the file belongs to.
    pub date: CalendarDate,
    text: String,
    metadata: EntryMetadata,
    line: usize,
    pub(crate) day: String,
    pub(crate) range: std::ops::Range<usize>,
}

impl TimedNote {
    /// Cuts the note whose heading is on `line` out of `entry`.
    pub fn cutting(line: usize, entry: &JournalEntry) -> Option<Self> {
        let (text, range) = Self::cut(line, &entry.text)?;
        Some(Self {
            id: entry.id.clone(),
            date: entry.date,
            text,
            metadata: entry.metadata.clone(),
            line,
            day: entry.text.clone(),
            range,
        })
    }

    /// The note's text: its heading and body, without trailing blank lines.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The day file's metadata when the note was cut.
    pub fn metadata(&self) -> &EntryMetadata {
        &self.metadata
    }

    /// The line its heading is on.
    pub fn line(&self) -> usize {
        self.line
    }

    /// The note's heading line.
    pub fn heading(&self) -> String {
        entry_text::lines(&self.text).first().copied().unwrap_or("").to_owned()
    }

    /// This note's text in another version of the day, found by its heading.
    pub fn text_in_version_of_the_day(&self, version: &str) -> Option<String> {
        Self::locate(&self.heading(), self.line, version, Some(&self.text)).map(|(_, text, _)| text)
    }

    /// The note after `text` was written into `day` at `range`.
    pub(crate) fn written(&self, text: String, day: String, range: std::ops::Range<usize>, metadata: EntryMetadata) -> Self {
        Self {
            id: self.id.clone(),
            date: self.date,
            line: line_number(range.start, &day),
            text,
            metadata,
            day,
            range,
        }
    }

    /// The text and byte range of the note on `line` in `day`: from its
    /// heading to the end of its last non-blank line (a leading BOM excluded).
    pub(crate) fn cut(line: usize, day: &str) -> Option<(String, std::ops::Range<usize>)> {
        let whole = TimedEntries::byte_range(line, day)?;
        let bytes = day.as_bytes();
        let end = end_of_content(bytes, &whole);
        let mut start = whole.start;
        if start == 0 && bytes.starts_with(&entry_text::BYTE_ORDER_MARK) {
            start = entry_text::BYTE_ORDER_MARK.len();
        }
        let range = start.min(end)..end;
        Some((String::from_utf8_lossy(&bytes[range.clone()]).into_owned(), range))
    }

    /// `day` with `range` replaced by `text`, adding a line break when the
    /// text would otherwise run into the following line. Returns the new day
    /// and the range the text now occupies.
    pub(crate) fn splice(text: &str, day: &str, range: &std::ops::Range<usize>) -> (String, std::ops::Range<usize>) {
        let bytes = day.as_bytes();
        let lower = range.start.min(bytes.len());
        let upper = range.end.max(lower).min(bytes.len());
        let mut replacement = text.as_bytes().to_vec();
        if upper < bytes.len() && bytes[upper] != b'\n' && bytes[upper] != b'\r' && replacement.last() != Some(&b'\n') {
            replacement.push(b'\n');
        }
        let mut spliced = bytes[..lower].to_vec();
        spliced.extend_from_slice(&replacement);
        spliced.extend_from_slice(&bytes[upper..]);
        let len = replacement.len();
        (String::from_utf8_lossy(&spliced).into_owned(), lower..lower + len)
    }

    /// `day` with `text` appended as a new note after a blank line.
    pub(crate) fn appending(text: &str, day: &str) -> (String, std::ops::Range<usize>) {
        let kept = day.trim_end();
        let newline = entry_text::line_ending(day);
        let prefix = if kept.is_empty() { String::new() } else { format!("{kept}{newline}{newline}") };
        let start = prefix.len();
        let ending = if text.ends_with('\n') { "" } else { newline };
        (format!("{prefix}{text}{ending}"), start..start + text.len())
    }

    /// Finds the note with `heading` in `day`: the one with exactly `text` if
    /// there is one, otherwise the one nearest `line`.
    pub(crate) fn locate(
        heading: &str,
        line: usize,
        day: &str,
        text: Option<&str>,
    ) -> Option<(usize, String, std::ops::Range<usize>)> {
        let lines = entry_text::lines(day);
        let wanted = entry_text::lines(heading).first().copied().unwrap_or("");
        TimedEntries::parse_with_preview(day, Some(0))
            .entries
            .iter()
            .map(|e| e.line)
            .filter(|found| *found < lines.len() && lines[*found] == wanted)
            .filter_map(|found| Self::cut(found, day).map(|(t, r)| (found, t, r)))
            .min_by_key(|(found, candidate, _)| {
                (usize::from(Some(candidate.as_str()) != text), found.abs_diff(line))
            })
    }
}

/// The end of a note's content: past its last non-whitespace byte, to the end
/// of that line.
fn end_of_content(bytes: &[u8], range: &std::ops::Range<usize>) -> usize {
    let mut last = range.end;
    while last > range.start && matches!(bytes[last - 1], b' ' | b'\t' | b'\n' | b'\r') {
        last -= 1;
    }
    let mut end = last;
    while end < range.end && bytes[end] != b'\n' && bytes[end] != b'\r' {
        end += 1;
    }
    end.max(range.start)
}

/// The zero-based line `offset` falls on.
fn line_number(offset: usize, day: &str) -> usize {
    day.as_bytes()[..offset.min(day.len())].iter().filter(|b| **b == b'\n').count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> JournalEntry {
        JournalEntry {
            id: EntryId::new("2026-09-09"),
            date: CalendarDate::new(2026, 9, 9),
            text: text.to_owned(),
            metadata: EntryMetadata::default(),
        }
    }

    #[test]
    fn cuts_and_splices_back() {
        let day = "# 2026-09-09 08:00 - A\none\n\n# 2026-09-09 09:00 - B\ntwo\n";
        let note = TimedNote::cutting(3, &entry(day)).unwrap();
        assert_eq!(note.text(), "# 2026-09-09 09:00 - B\ntwo");
        let (spliced, _) = TimedNote::splice("# 2026-09-09 09:00 - B\nTWO", day, &note.range);
        assert_eq!(spliced, "# 2026-09-09 08:00 - A\none\n\n# 2026-09-09 09:00 - B\nTWO\n");
    }

    #[test]
    fn finds_itself_in_a_changed_day() {
        let day = "# 2026-09-09 09:00 - B\ntwo\n";
        let note = TimedNote::cutting(0, &entry(day)).unwrap();
        let changed = "intro\n\n# 2026-09-09 09:00 - B\ntwo\n";
        assert_eq!(note.text_in_version_of_the_day(changed).as_deref(), Some("# 2026-09-09 09:00 - B\ntwo"));
    }
}
