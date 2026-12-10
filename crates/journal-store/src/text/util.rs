//! Small string helpers that stand in for Foundation's.
//!
//! Swift's `String` works in grapheme clusters ("characters") and Foundation
//! trims by character sets. These helpers spell out the same behaviour in Rust
//! so the ported algorithms read like their originals and give the same
//! answers.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// Whether `c` is a line break, in the sense of Foundation's `.newlines`.
pub fn is_newline(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// Whether `c` is whitespace but not a line break: Foundation's `.whitespaces`.
pub fn is_inline_space(c: char) -> bool {
    c.is_whitespace() && !is_newline(c)
}

/// Trims spaces and tabs, but not line breaks (`.whitespaces`).
pub fn trim_spaces(text: &str) -> &str {
    text.trim_matches(is_inline_space)
}

/// Trims whitespace and line breaks (`.whitespacesAndNewlines`).
pub fn trim_all(text: &str) -> &str {
    text.trim()
}

/// The number of user-perceived characters (grapheme clusters) in `text`:
/// what Swift's `String.count` answers.
pub fn char_count(text: &str) -> usize {
    text.graphemes(true).count()
}

/// The first `n` user-perceived characters of `text` (Swift's `prefix(_:)`).
pub fn prefix_chars(text: &str, n: usize) -> &str {
    match text.grapheme_indices(true).nth(n) {
        Some((index, _)) => &text[..index],
        None => text,
    }
}

/// Folds case and strips diacritics, for case- and diacritic-insensitive
/// comparison (Foundation's `[.caseInsensitive, .diacriticInsensitive]`).
pub fn fold(text: &str) -> String {
    text.nfd().filter(|c| !is_combining_mark(*c)).collect::<String>().to_lowercase()
}

/// Whether `haystack` contains `needle`, ignoring case and diacritics.
pub fn contains_folded(haystack: &str, needle: &str) -> bool {
    fold(haystack).contains(&fold(needle))
}

/// Case-insensitive equality (`compare(_:options: .caseInsensitive)`).
pub fn eq_ignoring_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Orders two names the way Finder does (`localizedStandardCompare`): case
/// insensitive, with runs of digits compared by value, so `Day 2` sorts
/// before `Day 10`.
///
/// With the `icu` feature this is the Unicode Collation Algorithm (CLDR root
/// order, accents after base letters, numbers by value), which also orders
/// names in other scripts and with punctuation as people expect. Without it,
/// names are compared by their folded code points, which agrees for most
/// Latin-script names.
pub fn standard_compare(a: &str, b: &str) -> std::cmp::Ordering {
    #[cfg(feature = "icu")]
    {
        collation::compare(a, b)
    }
    #[cfg(not(feature = "icu"))]
    {
        folded_compare(a, b)
    }
}

/// The ICU4X collator behind [`standard_compare`].
#[cfg(feature = "icu")]
mod collation {
    use std::sync::OnceLock;

    use icu_collator::options::{CollatorOptions, Strength};
    use icu_collator::preferences::CollationNumericOrdering;
    use icu_collator::{Collator, CollatorBorrowed, CollatorPreferences};

    /// One collator for the process: building it reads the compiled data.
    static COLLATOR: OnceLock<Option<CollatorBorrowed<'static>>> = OnceLock::new();

    pub(super) fn compare(a: &str, b: &str) -> std::cmp::Ordering {
        let collator = COLLATOR.get_or_init(|| {
            let mut preferences = CollatorPreferences::default();
            preferences.numeric_ordering = Some(CollationNumericOrdering::True);
            let mut options = CollatorOptions::default();
            // Base letters and accents count; case does not.
            options.strength = Some(Strength::Secondary);
            Collator::try_new(preferences, options).ok()
        });
        match collator {
            Some(collator) => collator.compare(a, b),
            // The compiled data is part of the binary; this cannot fail in
            // practice, but sorting must not panic.
            None => super::folded_compare(a, b),
        }
    }
}

/// [`standard_compare`] without ICU: folded code points, numbers by value.
fn folded_compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = (fold(a), fold(b));
    let (mut left, mut right) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (left.peek().copied(), right.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut run = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        run.push(c);
                        it.next();
                    }
                    run
                };
                let (l, r) = (take(&mut left), take(&mut right));
                let (lt, rt) = (l.trim_start_matches('0'), r.trim_start_matches('0'));
                let order = lt.len().cmp(&rt.len()).then_with(|| lt.cmp(rt));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                left.next();
                right.next();
            }
        }
    }
}

/// Percent-decodes `text`, or `None` if the result would not be UTF-8
/// (Foundation's `removingPercentEncoding`).
pub fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let value = u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Percent-decodes `text`, falling back to it unchanged.
pub fn percent_decode_or_keep(text: &str) -> String {
    percent_decode(text).unwrap_or_else(|| text.to_owned())
}

/// Percent-encodes everything not allowed in a URL path
/// (`.urlPathAllowed`).
pub fn percent_encode_path(text: &str) -> String {
    percent_encode_except(text, |b| {
        b.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=:@/".contains(&b)
    })
}

/// Percent-encodes every byte for which `keep` is false.
pub fn percent_encode_except(text: &str, keep: impl Fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if keep(byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The extension after the last dot of a file name, or `""` (a leading dot
/// does not start an extension), as `NSString.pathExtension` answers it.
pub fn path_extension(name: &str) -> &str {
    let last = name.rsplit('/').next().unwrap_or(name);
    match last.rfind('.') {
        Some(0) | None => "",
        Some(dot) => &last[dot + 1..],
    }
}

/// The name without its extension (`NSString.deletingPathExtension`).
pub fn deleting_path_extension(name: &str) -> &str {
    let ext = path_extension(name);
    if ext.is_empty() {
        name
    } else {
        &name[..name.len() - ext.len() - 1]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_compare_orders_numbers_by_value() {
        use std::cmp::Ordering::*;
        assert_eq!(standard_compare("Day 2", "day 10"), Less);
        assert_eq!(standard_compare("b", "A"), Greater);
        assert_eq!(standard_compare("x", "X"), Equal);
    }

    #[test]
    fn standard_compare_keeps_accented_letters_with_their_base_letter() {
        use std::cmp::Ordering::*;
        assert_eq!(standard_compare("Äpfel", "Birnen"), Less);
        assert_eq!(standard_compare("Ölbaum", "Pflaume"), Less);
        assert_eq!(standard_compare("Page 9", "page 10"), Less);
    }

    #[test]
    fn folding_ignores_case_and_accents() {
        assert!(contains_folded("Café au lait", "CAFE"));
    }

    #[test]
    fn extensions() {
        assert_eq!(path_extension("a.b.md"), "md");
        assert_eq!(path_extension(".hidden"), "");
        assert_eq!(deleting_path_extension("photo.JPG"), "photo");
    }
}
