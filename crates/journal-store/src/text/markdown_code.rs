//! Where the code is in a Markdown text, so link rewriting can leave it be.

use std::ops::Range;

/// The byte ranges of `markdown` that are code: fenced blocks (from the
/// opening fence to the end of the closing one, or to the end of the text if
/// never closed) and inline code spans (backtick runs of equal length, within
/// one paragraph). Sorted by start.
pub fn ranges(markdown: &str) -> Vec<Range<usize>> {
    let mut result: Vec<Range<usize>> = Vec::new();
    let mut fence: Option<(u8, usize, usize)> = None; // marker, length, start
    let mut paragraph: Option<(usize, usize)> = None; // first line start, last line end
    let close_paragraph = |paragraph: &mut Option<(usize, usize)>, result: &mut Vec<Range<usize>>| {
        if let Some((start, end)) = paragraph.take() {
            result.extend(spans(markdown, start, end));
        }
    };

    let mut line_start = 0;
    while line_start < markdown.len() {
        let line_end = markdown[line_start..].find('\n').map_or(markdown.len(), |i| line_start + i);
        let line = &markdown[line_start..line_end];
        let next = if line_end < markdown.len() { line_end + 1 } else { line_end };

        if let Some((marker, length, start)) = fence {
            if let Some((run_marker, run_length)) = fence_run(line) {
                let after = &line.trim_start_matches(' ')[run_length..];
                if run_marker == marker && run_length >= length && after.chars().all(char::is_whitespace) {
                    result.push(start..line_end);
                    fence = None;
                }
            }
        } else if let Some((marker, length)) = fence_run(line).filter(|(marker, length)| {
            // A backtick fence's info string may not itself hold a backtick.
            *marker != b'`' || !line.trim_start_matches(' ')[*length..].contains('`')
        }) {
            close_paragraph(&mut paragraph, &mut result);
            fence = Some((marker, length, line_start));
        } else if line.chars().all(char::is_whitespace) {
            close_paragraph(&mut paragraph, &mut result);
        } else {
            paragraph = Some((paragraph.map_or(line_start, |(s, _)| s), line_end));
        }
        line_start = next;
    }
    if let Some((_, _, start)) = fence {
        result.push(start..markdown.len());
    }
    close_paragraph(&mut paragraph, &mut result);
    result.sort_by_key(|r| r.start);
    result
}

/// Whether `range` overlaps any of `code`.
pub fn contains(range: &Range<usize>, code: &[Range<usize>]) -> bool {
    code.iter().any(|c| {
        (c.start < range.end && range.start < c.end) || c.contains(&range.start)
    })
}

/// The fence a line opens or closes: its marker byte and run length, if the
/// line is indented at most three spaces and starts with three or more
/// backticks or tildes.
fn fence_run(line: &str) -> Option<(u8, usize)> {
    let indent = line.bytes().take_while(|b| *b == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line.as_bytes()[indent..];
    let first = *rest.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let length = rest.iter().take_while(|b| **b == first).count();
    (length >= 3).then_some((first, length))
}

/// The inline code spans between `start` and `end`. A backslash escapes the
/// character after it; an opening run with no closing run of the same length
/// is literal backticks.
fn spans(text: &str, start: usize, end: usize) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut result = Vec::new();
    let mut index = start;
    while index < end {
        if bytes[index] != b'`' {
            index += if bytes[index] == b'\\' { 2 } else { 1 };
            continue;
        }
        let open = index;
        let mut length = 0;
        while index < end && bytes[index] == b'`' {
            length += 1;
            index += 1;
        }
        let mut search = index;
        let mut closed = None;
        while search < end {
            if bytes[search] != b'`' {
                search += 1;
                continue;
            }
            let mut run = 0;
            while search < end && bytes[search] == b'`' {
                run += 1;
                search += 1;
            }
            if run == length {
                closed = Some(search);
                break;
            }
        }
        if let Some(closed) = closed {
            result.push(open..closed);
            index = closed;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_fences_and_spans() {
        let text = "a `b` c\n\n```\ncode\n```\ntail";
        let found = ranges(text);
        assert_eq!(&text[found[0].clone()], "`b`");
        assert_eq!(&text[found[1].clone()], "```\ncode\n```");
    }

    #[test]
    fn unclosed_fence_runs_to_the_end() {
        let text = "x\n~~~\nopen";
        assert_eq!(ranges(text), vec![2..text.len()]);
    }
}
