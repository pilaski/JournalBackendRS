//! Line-level helpers every reader of an entry's text goes through.
//!
//! Files come from many editors: some write `\r\n`, some start with a byte
//! order mark. Everything that reads a line, and everything that writes text
//! back, goes through here so a Windows-written day keeps its line endings and
//! a BOM never shows up as part of a heading.

use super::util::trim_all;

/// The byte order mark some editors put at the start of a UTF-8 file.
pub const BYTE_ORDER_MARK: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Appends `addition` to `existing` as a new paragraph, in the existing
/// text's line ending. Returns `existing` unchanged when there is nothing to
/// add.
pub fn appending(addition: &str, existing: &str) -> String {
    let body = trim_all(addition);
    if body.is_empty() {
        return existing.to_owned();
    }
    let trimmed = trim_all(existing);
    let ending = line_ending(existing);
    let added = with_line_ending(ending, body);
    if trimmed.is_empty() {
        return added + ending;
    }
    format!("{trimmed}{ending}{ending}{added}{ending}")
}

/// Removes a leading byte order mark, saying whether there was one.
pub fn stripping_byte_order_mark(text: &str) -> (&str, bool) {
    match text.strip_prefix('\u{FEFF}') {
        Some(rest) => (rest, true),
        None => (text, false),
    }
}

/// The lines of `text`, without their `\r` and without a leading BOM.
///
/// Always at least one line: the empty text is one empty line, and a text
/// ending in a line break ends with an empty line, exactly as splitting on
/// `\n` gives.
pub fn lines(text: &str) -> Vec<&str> {
    raw_lines(text)
        .into_iter()
        .enumerate()
        .map(|(index, raw)| {
            let mut line = raw.strip_suffix('\r').unwrap_or(raw);
            if index == 0 {
                line = line.strip_prefix('\u{FEFF}').unwrap_or(line);
            }
            line
        })
        .collect()
}

/// The text split on `\n`, keeping any `\r` and any BOM.
pub fn raw_lines(text: &str) -> Vec<&str> {
    text.split('\n').collect()
}

/// Joins `lines` with the line ending of `original`, keeping its BOM.
pub fn joining<S: AsRef<str>>(lines: &[S], original: &str) -> String {
    let mark = if original.starts_with('\u{FEFF}') { "\u{FEFF}" } else { "" };
    let ending = line_ending(original);
    let joined: Vec<&str> = lines.iter().map(AsRef::as_ref).collect();
    format!("{mark}{}", joined.join(ending))
}

/// The line ending the text uses, judged by its first line break: `"\r\n"`
/// or `"\n"` (also for text with no line break at all).
pub fn line_ending(text: &str) -> &'static str {
    match text.find('\n') {
        Some(feed) if feed > 0 && text.as_bytes()[feed - 1] == b'\r' => "\r\n",
        _ => "\n",
    }
}

/// `text` with every line ending replaced by `ending`.
pub fn with_line_ending(ending: &str, text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    if ending == "\n" {
        unified
    } else {
        unified.replace('\n', ending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_crlf_when_appending() {
        assert_eq!(appending("more", "# Day\r\nfirst\r\n"), "# Day\r\nfirst\r\n\r\nmore\r\n");
    }

    #[test]
    fn lines_strip_cr_and_bom() {
        assert_eq!(lines("\u{FEFF}# A\r\nb"), vec!["# A", "b"]);
        assert_eq!(lines(""), vec![""]);
    }

    #[test]
    fn joining_keeps_bom_and_ending() {
        assert_eq!(joining(&["a", "b"], "\u{FEFF}x\r\ny"), "\u{FEFF}a\r\nb");
    }
}
