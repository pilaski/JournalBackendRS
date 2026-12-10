//! A list row's title and excerpt, read from an entry's Markdown.

use super::entry_text;
use super::util::{char_count, prefix_chars, trim_spaces};

/// The first heading and a short run of prose from an entry.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EntryPreview {
    /// The text of the first ATX heading, inline markup removed.
    pub title: Option<String>,
    /// The first paragraph of prose, at most [`EntryPreview::EXCERPT_LIMIT`]
    /// characters, ending in `…` when cut.
    pub excerpt: Option<String>,
}

impl EntryPreview {
    /// The longest excerpt, in characters.
    pub const EXCERPT_LIMIT: usize = 140;

    /// Reads a preview from `markdown`, looking at no more than the first 40
    /// lines: a preview is about the start of an entry, and a long day should
    /// not cost more to list than a short one.
    pub fn extract(markdown: &str) -> Self {
        Self::extract_with_budget(markdown, 40)
    }

    /// [`extract`](Self::extract) with an explicit line budget.
    pub fn extract_with_budget(markdown: &str, line_budget: usize) -> Self {
        let mut title: Option<String> = None;
        let mut words: Vec<String> = Vec::new();
        let mut length = 0usize;
        for (seen, raw) in entry_text::lines(markdown).into_iter().enumerate() {
            if seen + 1 > line_budget {
                break;
            }
            let line = trim_spaces(raw);
            if line.is_empty() {
                // The excerpt is the first paragraph; a blank line ends it.
                if !words.is_empty() {
                    break;
                }
                continue;
            }
            if let Some(heading) = heading_text(line) {
                title.get_or_insert(heading);
                continue;
            }
            if line.starts_with("---") || line.starts_with("***") || line.starts_with("___") {
                continue; // A thematic break says nothing about the entry.
            }
            let cleaned = strip_inline_markup(line);
            if cleaned.is_empty() {
                continue;
            }
            let count = char_count(&cleaned);
            if length + count > Self::EXCERPT_LIMIT {
                let remaining = Self::EXCERPT_LIMIT.saturating_sub(length);
                if remaining > 0 {
                    words.push(format!("{}…", prefix_chars(&cleaned, remaining)));
                }
                break;
            }
            words.push(cleaned);
            length += count + 1;
        }
        let excerpt = (!words.is_empty()).then(|| words.join(" "));
        Self { title, excerpt }
    }
}

/// The text of an ATX heading (`# Title`), or `None` for any other line.
fn heading_text(line: &str) -> Option<String> {
    let hashes = line.bytes().take(6).take_while(|b| *b == b'#').count();
    if hashes == 0 || line.as_bytes().get(hashes) != Some(&b' ') {
        return None;
    }
    let text = line[hashes..].trim_matches(|c| c == '#' || c == ' ' || c == '\t');
    let stripped = strip_inline_markup(text);
    (!stripped.is_empty()).then_some(stripped)
}

/// Removes the Markdown a row would show as noise: quote markers, a list
/// bullet, emphasis, code ticks, and link syntax (keeping the link's text).
pub(crate) fn strip_inline_markup(line: &str) -> String {
    let mut text = line;
    while let Some(rest) = text.strip_prefix('>') {
        text = trim_spaces(rest);
    }
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = text.strip_prefix(bullet) {
            text = rest;
            break;
        }
    }
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        let rest = &text[index..];
        let character = rest.chars().next().expect("index is on a char boundary");
        if character == '[' {
            if let Some(close) = rest.find(']') {
                let after = &rest[close + 1..];
                if after.starts_with('(') {
                    if let Some(paren) = after.find(')') {
                        result.push_str(&rest[1..close]);
                        index += close + 1 + paren + 1;
                        continue;
                    }
                }
            }
        }
        if !matches!(character, '*' | '_' | '`') {
            result.push(character);
        }
        index += character.len_utf8();
    }
    trim_spaces(&result).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_title_and_first_paragraph() {
        let preview = EntryPreview::extract("# A *good* day\n\nWent to [the park](x.md).\nSunny.\n\nLater.");
        assert_eq!(preview.title.as_deref(), Some("A good day"));
        assert_eq!(preview.excerpt.as_deref(), Some("Went to the park. Sunny."));
    }

    #[test]
    fn cuts_long_excerpts() {
        let long = "word ".repeat(60);
        let excerpt = EntryPreview::extract(&long).excerpt.unwrap();
        assert!(excerpt.ends_with('…'));
        assert_eq!(char_count(&excerpt), EntryPreview::EXCERPT_LIMIT + 1);
    }

    #[test]
    fn hash_without_space_is_not_a_heading() {
        assert_eq!(EntryPreview::extract("#tag only").title, None);
    }
}
