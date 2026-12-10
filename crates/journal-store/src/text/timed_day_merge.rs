//! A three-way merge of a day kept as timed notes.

use std::collections::HashMap;

use super::entry_text;
use super::timed_entries::TimedEntries;
use super::timed_note::TimedNote;

/// Merges two edits of a day note by note.
///
/// When this device and another both changed the same day file, but each
/// changed (or added) *different* notes, there is no real clash: the merge
/// takes theirs as the base text, splices in each note only we changed,
/// and appends the notes only we added. Anything it cannot settle note by
/// note -- the same note changed on both sides, loose text changed here,
/// duplicate headings -- returns `None`, and the clash goes to the user.
pub fn merged(base: &str, mine: &str, theirs: &str) -> Option<String> {
    let (base, mine, theirs) = (Split::new(base)?, Split::new(mine)?, Split::new(theirs)?);
    if base.notes.is_empty() && mine.notes.is_empty() && theirs.notes.is_empty() {
        return None;
    }
    if mine.between != base.between {
        return None;
    }
    let preamble = pick(&base.preamble, &mine.preamble, &theirs.preamble)?;

    let mut chosen: HashMap<&str, &str> = HashMap::new();
    for (heading, was) in &base.texts {
        let ours = mine.texts.get(heading)?;
        let there = theirs.texts.get(heading)?;
        chosen.insert(heading.as_str(), pick(was, ours, there)?);
    }
    let mut appended = Vec::new();
    for note in &mine.notes {
        if base.texts.contains_key(&note.heading) {
            continue;
        }
        match theirs.texts.get(&note.heading) {
            Some(there) if *there != note.text => return None,
            Some(_) => {}
            None => appended.push(note.text.as_str()),
        }
    }

    let mut day = theirs.text.clone();
    for note in theirs.notes.iter().rev() {
        if let Some(text) = chosen.get(note.heading.as_str()) {
            if *text != note.text {
                day = TimedNote::splice(text, &day, &note.range).0;
            }
        }
    }
    if preamble != theirs.preamble {
        day = format!("{preamble}{}", &day[theirs.preamble.len()..]);
    }
    for text in appended {
        day = TimedNote::appending(text, &day).0;
    }
    Some(day)
}

/// The side that changed, if only one did (or both the same way).
fn pick<'a>(base: &'a str, mine: &'a str, theirs: &'a str) -> Option<&'a str> {
    if mine == theirs {
        Some(mine)
    } else if mine == base {
        Some(theirs)
    } else if theirs == base {
        Some(mine)
    } else {
        None
    }
}

/// One note of a split day.
struct Note {
    heading: String,
    text: String,
    range: std::ops::Range<usize>,
}

/// A day split into what comes before the first note, the notes, and the
/// loose text between and after them.
struct Split {
    text: String,
    preamble: String,
    notes: Vec<Note>,
    texts: HashMap<String, String>,
    /// The non-blank loose lines after the preamble, trimmed.
    between: String,
}

impl Split {
    /// Splits `text`, or `None` if two notes share a heading.
    fn new(text: &str) -> Option<Self> {
        let lines = entry_text::lines(text);
        let mut notes: Vec<Note> = TimedEntries::parse_with_preview(text, Some(0))
            .entries
            .iter()
            .filter(|e| e.line < lines.len())
            .filter_map(|e| {
                TimedNote::cut(e.line, text).map(|(cut, range)| Note { heading: lines[e.line].to_owned(), text: cut, range })
            })
            .collect();
        notes.sort_by_key(|n| n.range.start);
        let mut texts = HashMap::new();
        for note in &notes {
            if texts.insert(note.heading.clone(), note.text.clone()).is_some() {
                return None;
            }
        }
        let bytes = text.as_bytes();
        let start = notes.first().map_or(bytes.len(), |n| n.range.start);
        let mut outside = Vec::new();
        let mut cursor = start;
        for note in &notes {
            if note.range.start > cursor {
                outside.extend_from_slice(&bytes[cursor..note.range.start]);
            }
            cursor = cursor.max(note.range.end);
        }
        if cursor < bytes.len() {
            outside.extend_from_slice(&bytes[cursor..]);
        }
        let between = String::from_utf8_lossy(&outside)
            .split(super::util::is_newline)
            .map(super::util::trim_spaces)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        Some(Self {
            text: text.to_owned(),
            preamble: String::from_utf8_lossy(&bytes[..start]).into_owned(),
            notes,
            texts,
            between,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_edits_to_different_notes() {
        let base = "# 2026-09-09 08:00 - A\none\n\n# 2026-09-09 09:00 - B\ntwo\n";
        let mine = "# 2026-09-09 08:00 - A\nONE\n\n# 2026-09-09 09:00 - B\ntwo\n";
        let theirs = "# 2026-09-09 08:00 - A\none\n\n# 2026-09-09 09:00 - B\nTWO\n";
        assert_eq!(
            merged(base, mine, theirs).as_deref(),
            Some("# 2026-09-09 08:00 - A\nONE\n\n# 2026-09-09 09:00 - B\nTWO\n")
        );
    }

    #[test]
    fn appends_notes_added_here() {
        let base = "# 2026-09-09 08:00 - A\none\n";
        let mine = "# 2026-09-09 08:00 - A\none\n\n# 2026-09-09 10:00 - C\nnew\n";
        let theirs = "# 2026-09-09 08:00 - A\nONE\n";
        assert_eq!(
            merged(base, mine, theirs).as_deref(),
            Some("# 2026-09-09 08:00 - A\nONE\n\n# 2026-09-09 10:00 - C\nnew\n")
        );
    }

    #[test]
    fn refuses_a_real_clash() {
        let base = "# 2026-09-09 08:00 - A\none\n";
        assert_eq!(merged(base, "# 2026-09-09 08:00 - A\nx\n", "# 2026-09-09 08:00 - A\ny\n"), None);
    }
}
