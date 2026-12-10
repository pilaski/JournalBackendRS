//! A day kept as several timed notes: `# 2026-09-09 14:30 - Lunch`.
//!
//! A journal can hold one file per day and still have several entries in it,
//! each under its own dated (and optionally timed) heading. This module reads
//! such a file as its notes, and edits one note without touching the others.

use serde::{Deserialize, Serialize};

use super::entry_tags;
use super::entry_text;
use super::util::{eq_ignoring_case, trim_spaces};
use crate::backend::EntryQuery;
use crate::model::CalendarDate;

/// A time on the clock, to the minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TimeOfDay {
    /// 0...23.
    pub hour: u32,
    /// 0...59.
    pub minute: u32,
}

impl TimeOfDay {
    /// A time, or `None` if the hour or minute is out of range.
    pub fn new(hour: u32, minute: u32) -> Option<Self> {
        (hour <= 23 && minute <= 59).then_some(Self { hour, minute })
    }

    /// The time an instant shows in `zone`.
    pub fn from_instant<Tz: chrono::TimeZone>(instant: &chrono::DateTime<Tz>) -> Self {
        use chrono::Timelike;
        Self { hour: instant.hour(), minute: instant.minute() }
    }

    /// `HH:mm`.
    pub fn text(&self) -> String {
        format!("{:02}:{:02}", self.hour, self.minute)
    }

    /// Minutes since midnight.
    fn minutes(&self) -> i64 {
        i64::from(self.hour * 60 + self.minute)
    }
}

/// One timed note, as a list shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimedEntry {
    /// The day its heading names.
    pub date: CalendarDate,
    /// The time its heading names, if any.
    pub time: Option<TimeOfDay>,
    /// The heading's text after the date and time.
    pub title: String,
    /// The zero-based line of its heading in the file.
    pub line: usize,
    /// Its text below the heading, trimmed of blank lines; a preview, when
    /// `is_truncated`.
    pub body: String,
    /// Whether `body` was cut short.
    pub is_truncated: bool,
}

impl TimedEntry {
    /// A stable identity within one day: date and heading line.
    pub fn id(&self) -> String {
        format!("{}#{}", self.date.iso8601(), self.line)
    }

    /// Whether the note matches a search: a `#tag` among its tags, or the
    /// text anywhere in its heading or body (ignoring case).
    pub fn matches(&self, query: &EntryQuery) -> bool {
        let needle = query.text.trim();
        if needle.is_empty() {
            return true;
        }
        let whole = format!("{}\n{}", TimedEntries::heading(self.date, self.time, &self.title, 1), self.body);
        if let Some(wanted) = needle.strip_prefix('#') {
            if wanted.is_empty() {
                return false;
            }
            return entry_tags::extract(&whole).iter().any(|t| eq_ignoring_case(t, wanted));
        }
        whole.to_lowercase().contains(&needle.to_lowercase())
    }
}

/// A file read as timed notes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimedEntries {
    /// The notes, in file order.
    pub entries: Vec<TimedEntry>,
    /// Whether the file holds text outside any note (beyond a date title,
    /// thematic breaks and blank lines).
    pub has_loose_text: bool,
}

/// An ATX heading's level and text.
pub(crate) struct AtxHeading {
    pub level: usize,
    pub text: String,
}

/// A heading that opens a timed note.
#[derive(Clone, Debug, PartialEq)]
struct TimedHeading {
    level: usize,
    date: CalendarDate,
    time: Option<TimeOfDay>,
    title: String,
}

/// An open code fence: its marker and run length.
#[derive(Clone, Copy)]
struct Fence {
    marker: char,
    length: usize,
}

impl Fence {
    /// The fence `line` opens, if it opens one.
    fn opening(line: &str) -> Option<Self> {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            return None;
        }
        let first = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
        let run = trimmed.chars().take_while(|c| *c == first).count();
        if run < 3 || (first == '`' && trimmed[run..].contains('`')) {
            return None;
        }
        Some(Self { marker: first, length: run })
    }

    /// Whether `line` closes this fence.
    fn is_closed_by(&self, line: &str) -> bool {
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            return false;
        }
        let run = trimmed.chars().take_while(|c| *c == self.marker).count();
        run >= self.length && trimmed[run..].chars().all(char::is_whitespace)
    }
}

/// Whether a line is nothing but whitespace.
fn is_blank(line: &str) -> bool {
    line.chars().all(char::is_whitespace)
}

impl TimedEntries {
    /// The most body lines a parsed preview keeps.
    pub const PREVIEW_LINE_LIMIT: usize = 20;

    /// A file that was read and has no timed notes.
    pub fn empty() -> Self {
        Self::default()
    }

    /// The notes newest first: by day, then time (untimed last within a day),
    /// then by position (later first).
    pub fn newest_first(&self) -> Vec<TimedEntry> {
        let mut sorted = self.entries.clone();
        sorted.sort_by(|l, r| {
            r.date
                .cmp(&l.date)
                .then_with(|| {
                    let left = l.time.map_or(-1, |t| t.minutes());
                    let right = r.time.map_or(-1, |t| t.minutes());
                    right.cmp(&left)
                })
                .then_with(|| r.line.cmp(&l.line))
        });
        sorted
    }

    /// Reads `markdown` as timed notes, keeping at most
    /// [`PREVIEW_LINE_LIMIT`](Self::PREVIEW_LINE_LIMIT) body lines of each.
    pub fn parse(markdown: &str) -> Self {
        Self::parse_with_preview(markdown, Some(Self::PREVIEW_LINE_LIMIT))
    }

    /// Reads `markdown` as timed notes, keeping at most `preview_lines` body
    /// lines of each (all of them for `None`).
    ///
    /// A note starts at a heading that is a date, optionally followed by a
    /// time and a separated title, and runs until the next such heading or a
    /// heading of a higher level. Headings inside code fences are text.
    pub fn parse_with_preview(markdown: &str, preview_lines: Option<usize>) -> Self {
        let mut result = Self::default();
        let mut current: Option<(TimedHeading, usize, Vec<&str>)> = None;
        let mut fence: Option<Fence> = None;

        let close = |current: &mut Option<(TimedHeading, usize, Vec<&str>)>, result: &mut Self| {
            let Some((heading, line, lines)) = current.take() else { return };
            // A heading that is only the date, with nothing under it, is a
            // day's title, not a note.
            if heading.time.is_none() && heading.title.is_empty() && lines.iter().all(|l| is_blank(l)) {
                return;
            }
            result.entries.push(make_entry(&heading, line, &lines, preview_lines));
        };

        for (index, raw) in entry_text::lines(markdown).into_iter().enumerate() {
            if let Some(open) = fence {
                if open.is_closed_by(raw) {
                    fence = None;
                }
                match current.as_mut() {
                    Some(c) => c.2.push(raw),
                    None => result.note_loose(raw),
                }
                continue;
            }
            if let Some(opening) = Fence::opening(raw) {
                fence = Some(opening);
                match current.as_mut() {
                    Some(c) => c.2.push(raw),
                    None => result.note_loose(raw),
                }
                continue;
            }
            if let Some(heading) = atx_heading(raw) {
                if let Some(timed) = timed_heading(&heading.text, heading.level) {
                    close(&mut current, &mut result);
                    current = Some((timed, index, Vec::new()));
                    continue;
                }
                if current.as_ref().is_some_and(|c| heading.level < c.0.level) {
                    close(&mut current, &mut result);
                }
            }
            match current.as_mut() {
                Some(c) => c.2.push(raw),
                None => result.note_loose(raw),
            }
        }
        close(&mut current, &mut result);
        result
    }

    /// The note whose heading is on `line`, with its whole body.
    pub fn entry_at_line(line: usize, markdown: &str) -> Option<TimedEntry> {
        Self::parse_with_preview(markdown, None).entries.into_iter().find(|e| e.line == line)
    }

    /// The lines (heading included) of the note whose heading is on `line`.
    pub fn line_range(line: usize, markdown: &str) -> Option<std::ops::Range<usize>> {
        let all = entry_text::lines(markdown);
        let mut start: Option<usize> = None;
        let mut open_level = 0;
        let mut fence: Option<Fence> = None;
        for (index, raw) in all.iter().enumerate() {
            if let Some(open) = fence {
                if open.is_closed_by(raw) {
                    fence = None;
                }
                continue;
            }
            if let Some(opening) = Fence::opening(raw) {
                fence = Some(opening);
                continue;
            }
            let Some(heading) = atx_heading(raw) else { continue };
            if timed_heading(&heading.text, heading.level).is_some() {
                if let Some(start) = start {
                    return Some(start..index);
                }
                if index == line {
                    start = Some(index);
                    open_level = heading.level;
                }
                continue;
            }
            if let Some(start) = start {
                if heading.level < open_level {
                    return Some(start..index);
                }
            }
        }
        start.map(|s| s..all.len())
    }

    /// `markdown` without the note on `line`, trailing blank lines collapsed;
    /// `None` if there is no note there.
    pub fn removing(line: usize, markdown: &str) -> Option<String> {
        let range = Self::line_range(line, markdown)?;
        let mut all: Vec<&str> = entry_text::lines(markdown);
        all.drain(range);
        while all.len() > 1 && is_blank(all[all.len() - 1]) && is_blank(all[all.len() - 2]) {
            all.pop();
        }
        Some(entry_text::joining(&all, markdown))
    }

    /// `markdown` with `addition` appended as a paragraph to the note on
    /// `line`; `None` if there is no note there.
    pub fn appending(addition: &str, line: usize, markdown: &str) -> Option<String> {
        let range = Self::line_range(line, markdown)?;
        let mut all: Vec<&str> = entry_text::lines(markdown);
        let mut end = range.end;
        while end > range.start && is_blank(all[end - 1]) {
            end -= 1;
        }
        let mut inserted = vec![""];
        inserted.extend(entry_text::lines(addition));
        all.splice(end..end, inserted);
        Some(entry_text::joining(&all, markdown))
    }

    /// The byte range of the note on `line`, from the start of its heading to
    /// the end of its last line's break.
    pub fn byte_range(line: usize, markdown: &str) -> Option<std::ops::Range<usize>> {
        let lines = Self::line_range(line, markdown)?;
        let total = markdown.len();
        let mut offset = 0;
        let mut start = None;
        let mut end = total;
        for (index, text) in entry_text::raw_lines(markdown).iter().enumerate() {
            if index == lines.start {
                start = Some(offset);
            }
            offset += text.len() + 1;
            if index + 1 == lines.end {
                end = offset.min(total);
            }
        }
        let start = start?;
        Some(start..end.max(start))
    }

    /// `markdown` moved from day `old` to `new`: the date in the title heading
    /// and in the headings of that day's notes is rewritten.
    pub fn redating_day(markdown: &str, old: CalendarDate, new: CalendarDate) -> String {
        if old == new {
            return markdown.to_owned();
        }
        let timed: std::collections::HashSet<usize> = Self::parse_with_preview(markdown, Some(0))
            .entries
            .iter()
            .filter(|e| e.date == old)
            .map(|e| e.line)
            .collect();
        let (old_text, new_text) = (old.iso8601(), new.iso8601());
        entry_text::raw_lines(markdown)
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let Some(heading) = atx_heading(line) else { return line.to_owned() };
                let is_title = heading.text.trim_matches(super::util::is_newline) == old_text;
                if timed.contains(&index) || is_title {
                    line.replacen(&old_text, &new_text, 1)
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// A note's heading: `# 2026-09-09 14:30 - Title`, at `level` (1...6).
    pub fn heading(date: CalendarDate, time: Option<TimeOfDay>, title: &str, level: usize) -> String {
        let hashes = "#".repeat(level.clamp(1, 6));
        let mut text = date.iso8601();
        if let Some(time) = time {
            text.push(' ');
            text.push_str(&time.text());
        }
        let cleaned = title
            .split(super::util::is_newline)
            .map(trim_spaces)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !cleaned.is_empty() {
            text.push_str(" - ");
            text.push_str(&cleaned);
        }
        format!("{hashes} {text}")
    }

    /// A whole new note: its heading and, if not empty, its body.
    pub fn markdown(date: CalendarDate, time: Option<TimeOfDay>, title: &str, body: &str) -> String {
        let heading = Self::heading(date, time, title, 1);
        let text = body.trim();
        if text.is_empty() {
            heading
        } else {
            format!("{heading}\n\n{text}")
        }
    }

    /// Records that a line outside any note is real text, unless it is blank,
    /// a thematic break, an empty heading or a date title.
    fn note_loose(&mut self, line: &str) {
        if self.has_loose_text {
            return;
        }
        let trimmed = trim_spaces(line);
        if trimmed.is_empty() || is_thematic_break(trimmed) {
            return;
        }
        if let Some(heading) = atx_heading(line) {
            if heading.text.is_empty() || CalendarDate::parse_iso8601(&heading.text).is_some() {
                return;
            }
        }
        self.has_loose_text = true;
    }
}

/// An ATX heading (up to three spaces of indent, 1-6 hashes, then a space or
/// the end), with any closing hashes removed.
pub(crate) fn atx_heading(line: &str) -> Option<AtxHeading> {
    let indent = line.bytes().take(3).take_while(|b| *b == b' ').count();
    let after_indent = &line[indent..];
    let level = after_indent.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&level) {
        return None;
    }
    let rest = &after_indent[level..];
    if !(rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t')) {
        return None;
    }
    let mut text = trim_spaces(rest).to_owned();
    match text.rfind(|c| c != '#') {
        Some(last) => {
            let tail = &text[last + 1..];
            let before = text.as_bytes()[last];
            if !tail.is_empty() && (before == b' ' || before == b'\t') {
                text = trim_spaces(&text[..=last]).to_owned();
            }
        }
        None => text.clear(), // Nothing but hashes: an empty heading.
    }
    Some(AtxHeading { level, text })
}

/// Whether `c` separates a heading's date or time from its title.
fn is_separator(c: char) -> bool {
    matches!(c, '-' | '\u{2013}' | '\u{2014}' | ':')
}

/// Reads a heading's text as a timed note's: a date, then an optional time
/// (bare or in parentheses), then an optional separator and title. A bare
/// date counts only at levels 1-2 and only when nothing follows.
fn timed_heading(text: &str, level: usize) -> Option<TimedHeading> {
    let date = CalendarDate::parse_iso8601(text.get(..10)?)?;
    let mut rest = &text[10..];
    if rest.chars().next().is_some_and(|c| !c.is_whitespace() && !is_separator(c)) {
        return None;
    }
    rest = rest.trim_start();
    let mut time = None;
    if let Some(inner) = rest.strip_prefix('(') {
        let (found, after) = clock(inner)?;
        rest = after.strip_prefix(')')?;
        time = Some(found);
    } else if let Some((found, after)) = clock(rest) {
        time = Some(found);
        rest = after;
    }
    if time.is_some() && rest.chars().next().is_some_and(|c| !c.is_whitespace() && !is_separator(c)) {
        return None;
    }
    rest = rest.trim_start();
    let mut separated = false;
    if let Some(c) = rest.chars().next().filter(|c| is_separator(*c)) {
        separated = true;
        rest = rest[c.len_utf8()..].trim_start();
    }
    if time.is_none() && !separated && !(level <= 2 && rest.is_empty()) {
        return None;
    }
    Some(TimedHeading { level, date, time, title: trim_spaces(rest).to_owned() })
}

/// Reads `H:mm` or `HH:mm` from the start of `text`.
fn clock(text: &str) -> Option<(TimeOfDay, &str)> {
    let hour_digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if !(1..=2).contains(&hour_digits) {
        return None;
    }
    let rest = text[hour_digits..].strip_prefix(':')?;
    let minute_digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if minute_digits != 2 {
        return None;
    }
    let time = TimeOfDay::new(text[..hour_digits].parse().ok()?, rest[..2].parse().ok()?)?;
    Some((time, &rest[2..]))
}

/// Whether a trimmed line is `---`, `***` or `___` (spaces allowed).
fn is_thematic_break(trimmed: &str) -> bool {
    let marks: Vec<char> = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    marks.len() >= 3 && "-*_".contains(marks[0]) && marks.iter().all(|c| *c == marks[0])
}

/// Builds a note from its heading and lines, trimming blank lines and cutting
/// the body to `preview_lines`.
fn make_entry(heading: &TimedHeading, line: usize, lines: &[&str], preview_lines: Option<usize>) -> TimedEntry {
    let start = lines.iter().position(|l| !is_blank(l)).unwrap_or(lines.len());
    let end = lines.iter().rposition(|l| !is_blank(l)).map_or(start, |i| i + 1);
    let mut body = &lines[start..end.max(start)];
    let mut is_truncated = false;
    if let Some(limit) = preview_lines {
        if body.len() > limit {
            body = &body[..limit];
            is_truncated = true;
        }
    }
    TimedEntry {
        date: heading.date,
        time: heading.time,
        title: heading.title.clone(),
        line,
        body: body.join("\n"),
        is_truncated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: &str = "# 2026-09-09\n\nLoose words.\n\n## 2026-09-09 08:15 - Breakfast\nEggs.\n\n## 2026-09-09 (12:30) Lunch\n```\n# 2026-09-09 13:00 - not a note\n```\n# Other\nafter\n";

    #[test]
    fn parses_notes() {
        let parsed = TimedEntries::parse(DAY);
        // "after", below a higher heading that ended the last note.
        assert!(parsed.has_loose_text);
        // A date title with prose under it is a note of its own.
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].title, "");
        assert_eq!(parsed.entries[0].body, "Loose words.");
        assert_eq!(parsed.entries[1].title, "Breakfast");
        assert_eq!(parsed.entries[1].time, TimeOfDay::new(8, 15));
        assert_eq!(parsed.entries[2].time, TimeOfDay::new(12, 30));
        assert_eq!(parsed.entries[2].title, "Lunch");
        assert!(parsed.entries[2].body.contains("not a note"));
    }

    #[test]
    fn line_ranges_end_at_a_higher_heading() {
        assert_eq!(TimedEntries::line_range(7, DAY), Some(7..11));
        assert_eq!(TimedEntries::line_range(4, DAY), Some(4..7));
    }

    #[test]
    fn removes_and_appends() {
        let removed = TimedEntries::removing(4, DAY).unwrap();
        assert!(!removed.contains("Breakfast"));
        let appended = TimedEntries::appending("Toast.", 4, DAY).unwrap();
        assert!(appended.contains("Eggs.\n\nToast.\n\n## 2026-09-09 (12:30)"));
    }

    #[test]
    fn headings() {
        let heading = TimedEntries::heading(CalendarDate::new(2026, 1, 2), TimeOfDay::new(9, 5), "a\nb", 2);
        assert_eq!(heading, "## 2026-01-02 09:05 - a b");
        assert!(atx_heading("#hashtag").is_none());
        assert_eq!(atx_heading("## Title ##").unwrap().text, "Title");
    }

    #[test]
    fn redates() {
        let out = TimedEntries::redating_day(DAY, CalendarDate::new(2026, 9, 9), CalendarDate::new(2026, 9, 10));
        assert!(out.starts_with("# 2026-09-10\n"));
        assert!(out.contains("## 2026-09-10 08:15"));
        assert!(out.contains("# 2026-09-09 13:00 - not a note"), "headings in code stay");
    }
}
