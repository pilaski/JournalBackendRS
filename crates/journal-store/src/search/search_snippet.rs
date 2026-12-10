//! The bit of an entry around a search match, with the match marked.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use crate::backend::EntryQuery;
use crate::text::util::{fold, trim_spaces};

/// A short run of text around the first match, and where the matches are in
/// it (as character offsets into `text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchSnippet {
    /// The text shown, with `… ` / ` …` where it was cut.
    pub text: String,
    /// Where the matches are in `text`, in characters (Unicode scalars). A
    /// match on a tag includes its `#`.
    pub matches: Vec<Range<usize>>,
}

impl SearchSnippet {
    /// The words to look for: the query without leading `#`s.
    pub fn needle(text: &str) -> String {
        text.trim().trim_start_matches('#').to_owned()
    }

    /// The snippet of `text` around the first match of `needle`, with `before`
    /// and `after` characters of context cut at word boundaries; `None` if
    /// there is no match. Matching ignores case and diacritics; whitespace
    /// runs are flattened to one space.
    pub fn make(text: &str, needle: &str, before: usize, after: usize) -> Option<Self> {
        let typed = needle.trim();
        let wanted = if typed.starts_with('#') && typed.chars().count() > 1 { typed.to_owned() } else { Self::needle(needle) };
        if wanted.is_empty() {
            return None;
        }
        static SPACES: OnceLock<Regex> = OnceLock::new();
        let spaces = SPACES.get_or_init(|| Regex::new(r"\s+").expect("valid pattern"));
        let flat: Vec<char> = trim_spaces(&spaces.replace_all(text, " ")).chars().collect();
        let first = find_folded(&flat, &wanted, 0)?;

        let mut start = first.start.saturating_sub(before);
        let mut end = (first.end + after).min(flat.len());
        if start > 0 {
            if let Some(space) = flat[start..].iter().position(|c| *c == ' ').map(|i| start + i) {
                if space < first.start {
                    start = space + 1;
                }
            }
        }
        if end < flat.len() {
            if let Some(space) = flat[..end].iter().rposition(|c| *c == ' ') {
                if space > first.end {
                    end = space;
                }
            }
        }
        let area = &flat[start..end];
        let lead = if start > 0 { "… " } else { "" };
        let trail = if end < flat.len() { " …" } else { "" };
        let lead_len = lead.chars().count();

        let mut matches = Vec::new();
        let mut from = 0;
        while from < area.len() {
            let Some(found) = find_folded(area, &wanted, from) else { break };
            let hash = usize::from(found.start > 0 && area[found.start - 1] == '#');
            matches.push(found.start + lead_len - hash..found.end + lead_len);
            from = found.end.max(found.start + 1);
        }
        Some(Self { text: format!("{lead}{}{trail}", area.iter().collect::<String>()), matches })
    }

    /// The tags among `tags` the query matched: named exactly in its tags,
    /// equal to a `#word` query, or containing a plain query.
    pub fn matched_tags(tags: &[String], query: &EntryQuery) -> HashSet<String> {
        let wanted = fold(&Self::needle(&query.text));
        let named: HashSet<String> = query.tags.iter().map(|t| t.to_lowercase()).collect();
        let is_tag = trim_spaces(&query.text).starts_with('#');
        tags.iter()
            .filter(|tag| {
                if named.contains(&tag.to_lowercase()) {
                    return true;
                }
                if wanted.is_empty() {
                    return false;
                }
                if is_tag {
                    fold(tag) == wanted
                } else {
                    fold(tag).contains(&wanted)
                }
            })
            .cloned()
            .collect()
    }
}

/// The character range of the first case- and diacritic-insensitive match of
/// `needle` in `hay`, starting at character `from`.
fn find_folded(hay: &[char], needle: &str, from: usize) -> Option<Range<usize>> {
    let target = fold(needle);
    for start in from..hay.len() {
        let mut folded = String::new();
        for (offset, c) in hay[start..].iter().enumerate() {
            folded.push_str(&fold(&c.to_string()));
            if folded.len() >= target.len() {
                if folded == target {
                    return Some(start..start + offset + 1);
                }
                break;
            }
            if !target.starts_with(&folded) {
                break;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippets_mark_matches() {
        let snippet = SearchSnippet::make("We went to the Café and then the cafe again.", "cafe", 48, 120).unwrap();
        assert_eq!(snippet.text, "We went to the Café and then the cafe again.");
        assert_eq!(snippet.matches, vec![15..19, 33..37]);
    }

    #[test]
    fn long_texts_are_cut_at_words() {
        let text = format!("{} needle {}", "word ".repeat(30), "tail ".repeat(40));
        let snippet = SearchSnippet::make(&text, "needle", 10, 12).unwrap();
        assert!(snippet.text.starts_with("… "));
        assert!(snippet.text.ends_with(" …"));
        assert!(snippet.text.contains("needle"));
    }

    #[test]
    fn tag_matches() {
        let tags = vec!["Work".to_owned(), "workout".to_owned()];
        assert_eq!(SearchSnippet::matched_tags(&tags, &EntryQuery::text("#work")).len(), 1);
        assert_eq!(SearchSnippet::matched_tags(&tags, &EntryQuery::text("work")).len(), 2);
    }
}
