//! Hashtags in an entry's text.

use std::collections::HashSet;

use super::entry_text;
use super::util::trim_spaces;

/// Finds the `#tags` in Markdown, in the order first written, each once
/// (compared case-insensitively, keeping the first spelling).
///
/// A tag starts with `#` at the start of a line or after a space, tab, `(` or
/// `[`, and runs over letters, digits, `-`, `_` and `/`. Trailing `-`, `_`
/// and `.` are not part of it, and an all-digit run (`#1`) is not a tag.
/// Fence lines, indented code and inline code are skipped; a heading's `# `
/// is not a tag because a space follows the hash.
pub fn extract(markdown: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for line in entry_text::lines(markdown) {
        let trimmed = trim_spaces(line);
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            continue;
        }
        if line.starts_with("    ") || line.starts_with('\t') {
            continue;
        }
        for tag in tags_in_line(line) {
            if seen.insert(tag.to_lowercase()) {
                found.push(tag);
            }
        }
    }
    found
}

/// The tags on one line.
fn tags_in_line(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut result = Vec::new();
    let mut previous: Option<char> = None;
    let mut in_code = false;
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '`' {
            in_code = !in_code;
            previous = Some(character);
            index += 1;
            continue;
        }
        let starts_word = previous.map_or(true, |p| matches!(p, ' ' | '\t' | '(' | '['));
        if in_code || character != '#' || !starts_word {
            previous = Some(character);
            index += 1;
            continue;
        }
        let after_hash = index + 1;
        let (name, end) = read_name(&chars, after_hash);
        if let Some(name) = name {
            result.push(name);
        }
        previous = Some(if end > after_hash { chars[end - 1] } else { character });
        index = end;
    }
    result
}

/// Reads a tag name starting at `start`, returning it (if it is one) and the
/// index just past the characters consumed.
fn read_name(chars: &[char], start: usize) -> (Option<String>, usize) {
    let mut index = start;
    while index < chars.len() && is_name_character(chars[index]) {
        index += 1;
    }
    let mut name: String = chars[start..index].iter().collect();
    while name.ends_with(['-', '_', '.']) {
        name.pop();
    }
    if name.is_empty() || name.chars().all(char::is_numeric) {
        return (None, index);
    }
    (Some(name), index)
}

/// Whether `c` can be part of a tag name.
fn is_name_character(c: char) -> bool {
    c.is_alphabetic() || c.is_numeric() || matches!(c, '-' | '_' | '/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_tags_once_in_order() {
        assert_eq!(extract("#work and #Home, #work again (#trip-)"), vec!["work", "Home", "trip"]);
    }

    #[test]
    fn skips_headings_numbers_and_code() {
        assert!(extract("# Heading\n#1 and `#code`\n    #indented\n```\n").is_empty());
    }

    #[test]
    fn needs_a_word_start() {
        assert!(extract("a#b").is_empty());
    }
}
