//! The pictures, files and web links an entry's Markdown refers to.
//!
//! The scanner works on bytes: every marker it looks for (`[`, `]`, `(`, `)`,
//! `<`, `>`, quotes, backslash) is ASCII, so every range it returns starts and
//! ends on a character boundary even in text full of non-ASCII.

use std::collections::HashSet;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use super::markdown_code;
use super::util::{path_extension, percent_decode_or_keep};

/// A picture an entry shows from inside the journal, with where its path is
/// written so it can be rewritten in place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The path as written (not decoded).
    pub path: String,
    /// The byte range of the path in the text.
    pub range: Range<usize>,
    /// Whether the path was written in angle brackets (`(<a b.png>)`).
    pub was_bracketed: bool,
    /// Whether the reference is an HTML `<img src="…">` rather than Markdown.
    pub is_tag: bool,
}

/// What a link points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    /// A picture inside the journal.
    Picture,
    /// Some other file inside the journal.
    File,
    /// Something on the web.
    Web,
    /// Another page.
    Page,
}

/// A link found in an entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Link {
    /// What it points at.
    pub target: Target,
    /// The destination as written.
    pub path: String,
    /// The link's text (or a picture's alt text).
    pub label: String,
}

/// One link or image found by the scanner.
#[derive(Clone, Debug)]
struct Found {
    path: String,
    label: String,
    range: Range<usize>,
    was_bracketed: bool,
    is_image: bool,
    is_tag: bool,
}

impl Found {
    fn is_remote(&self) -> bool {
        let lower = self.path.to_lowercase();
        lower.starts_with("http://") || lower.starts_with("https://")
    }

    /// A relative path to a non-Markdown file inside the journal.
    fn is_resource(&self) -> bool {
        !self.is_remote()
            && !self.path.starts_with('#')
            && !has_scheme(&self.path)
            && is_relative_path(&self.path)
            && !is_markdown_document(&self.path)
    }
}

/// The pictures, files and web links in `markdown`, outside code. Links to
/// Markdown documents, fragments, other schemes and absolute paths are left
/// out.
pub fn links(markdown: &str) -> Vec<Link> {
    scan(markdown)
        .into_iter()
        .filter_map(|found| {
            let target = if found.is_remote() {
                Target::Web
            } else if is_markdown_document(&found.path)
                || found.path.starts_with('#')
                || has_scheme(&found.path)
                || !is_relative_path(&found.path)
            {
                return None;
            } else if found.is_image {
                Target::Picture
            } else {
                Target::File
            };
            Some(Link { target, path: found.path, label: found.label })
        })
        .collect()
}

/// Whether `path` is relative: not empty, not a URL, not absolute.
pub fn is_relative_path(path: &str) -> bool {
    if path.is_empty() || path.contains("://") {
        return false;
    }
    let decoded = percent_decode_or_keep(path);
    !decoded.starts_with('/') && !decoded.starts_with('~')
}

/// Whether `path` names a Markdown document (ignoring any fragment).
pub fn is_markdown_document(path: &str) -> bool {
    let decoded = percent_decode_or_keep(path);
    let bare = decoded.split('#').next().unwrap_or("").to_lowercase();
    bare.ends_with(".md") || bare.ends_with(".markdown")
}

/// Whether `path` starts with a URL scheme (`mailto:`, `tag:` …) rather than
/// being a path with a colon further in.
pub fn has_scheme(path: &str) -> bool {
    let Some(colon) = path.find(':') else { return false };
    if path.find('/').is_some_and(|slash| slash < colon) {
        return false;
    }
    let scheme = &path[..colon];
    !scheme.is_empty() && scheme.chars().all(|c| c.is_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// The pictures inside the journal that `markdown` shows.
pub fn references(markdown: &str) -> Vec<Reference> {
    scan(markdown)
        .into_iter()
        .filter(|f| f.is_image && !f.is_remote() && is_relative_path(&f.path) && !is_markdown_document(&f.path))
        .map(|f| Reference { path: f.path, range: f.range, was_bracketed: f.was_bracketed, is_tag: f.is_tag })
        .collect()
}

/// `markdown` with each picture reference `replacement` has a new path for
/// rewritten, escaped as needed.
pub fn rewriting(markdown: &str, replacement: impl Fn(&Reference) -> Option<String>) -> String {
    let mut result = markdown.to_owned();
    for reference in references(markdown).iter().rev() {
        if let Some(new) = replacement(reference) {
            let written = if reference.is_tag { new } else { escaped(&new, reference.was_bracketed) };
            result.replace_range(reference.range.clone(), &written);
        }
    }
    result
}

/// Links to Markdown documents inside the journal.
pub fn markdown_file_links(markdown: &str) -> Vec<Link> {
    scan(markdown)
        .into_iter()
        .filter(|f| {
            !f.is_remote()
                && !f.path.starts_with('#')
                && !has_scheme(&f.path)
                && is_relative_path(&f.path)
                && is_markdown_document(&f.path)
        })
        .map(|f| Link { target: Target::File, path: f.path, label: f.label })
        .collect()
}

/// Every resource path (picture or file inside the journal) in `markdown`,
/// each once, in order.
pub fn resource_paths(markdown: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    scan(markdown)
        .into_iter()
        .filter(Found::is_resource)
        .map(|f| f.path)
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// `markdown` with each resource path `replacement` has a new path for
/// rewritten.
pub fn rewriting_resources(markdown: &str, replacement: impl Fn(&str) -> Option<String>) -> String {
    let found: Vec<Found> = scan(markdown).into_iter().filter(Found::is_resource).collect();
    let mut result = markdown.to_owned();
    for reference in found.iter().rev() {
        if let Some(new) = replacement(&reference.path) {
            let written = if reference.is_tag { new } else { escaped(&new, reference.was_bracketed) };
            result.replace_range(reference.range.clone(), &written);
        }
    }
    result
}

/// The Markdown that shows the picture at `path`.
pub fn markdown_for_path(path: &str, alt: &str) -> String {
    format!("![{}]({})", escaped_label(alt), escaped(path, false))
}

/// The Markdown that links to the file at `path`.
pub fn link_for_path(path: &str, label: &str) -> String {
    format!("[{}]({})", escaped_label(label), escaped(path, false))
}

/// Whether a file name is a picture, by its extension.
pub fn is_picture(name: &str) -> bool {
    const KNOWN: [&str; 10] = ["jpg", "jpeg", "png", "gif", "heic", "heif", "webp", "tiff", "tif", "bmp"];
    KNOWN.contains(&path_extension(name).to_lowercase().as_str())
}

/// A label with its brackets and backslashes escaped.
pub(crate) fn escaped_label(label: &str) -> String {
    label.replace('\\', "\\\\").replace('[', "\\[").replace(']', "\\]")
}

/// A destination, in angle brackets if it holds a space or parenthesis (or
/// was written that way).
pub(crate) fn escaped(path: &str, was_bracketed: bool) -> String {
    if was_bracketed || path.contains([' ', '(', ')']) {
        format!("<{path}>")
    } else {
        path.to_owned()
    }
}

/// Every Markdown link/image and HTML `<img>` in `markdown`, outside code,
/// in order.
fn scan(markdown: &str) -> Vec<Found> {
    let code = markdown_code::ranges(markdown);
    let mut all = scan_brackets(markdown);
    let tags = scan_image_tags(markdown);
    if !tags.is_empty() {
        all.extend(tags);
        all.sort_by_key(|f| f.range.start);
    }
    if code.is_empty() {
        return all;
    }
    all.into_iter().filter(|f| !markdown_code::contains(&f.range, &code)).collect()
}

/// Markdown `[label](destination)` and `![alt](destination)`.
fn scan_brackets(markdown: &str) -> Vec<Found> {
    let bytes = markdown.as_bytes();
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|b| *b == b'[') {
        let open = index + offset;
        index = open + 1;
        let mut is_image = false;
        if open > 0 {
            match bytes[open - 1] {
                b'\\' => continue, // An escaped bracket opens nothing.
                b'!' => is_image = open < 2 || bytes[open - 2] != b'\\',
                _ => {}
            }
        }
        let Some(close) = closing_bracket(bytes, open) else { continue };
        let paren = close + 1;
        if paren >= bytes.len() || bytes[paren] != b'(' {
            continue;
        }
        let Some(destination) = destination_range(bytes, paren) else { continue };
        index = destination.after;
        found.push(Found {
            path: markdown[destination.range.clone()].to_owned(),
            label: markdown[open + 1..close].to_owned(),
            range: destination.range,
            was_bracketed: destination.was_bracketed,
            is_image,
            is_tag: false,
        });
    }
    found
}

/// HTML `<img … src="…" alt="…">` tags.
fn scan_image_tags(markdown: &str) -> Vec<Found> {
    let bytes = markdown.as_bytes();
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|b| *b == b'<') {
        let open = index + offset;
        index = open + 1;
        if let Some((tag, after)) = image_tag(markdown, open) {
            found.push(tag);
            index = after;
        }
    }
    found
}

/// Reads one `<img>` tag starting at `open`, returning it and the index after.
fn image_tag(markdown: &str, open: usize) -> Option<(Found, usize)> {
    let bytes = markdown.as_bytes();
    let mut i = open + 1;
    if bytes.len() < i + 3 || !bytes[i..i + 3].eq_ignore_ascii_case(b"img") {
        return None;
    }
    i += 3;
    if i >= bytes.len() || !(bytes[i].is_ascii_whitespace() || bytes[i] == b'>' || bytes[i] == b'/') {
        return None;
    }
    let mut source: Option<Range<usize>> = None;
    let mut label = String::new();
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            return None; // An unclosed tag is not a tag.
        }
        if bytes[i] == b'>' {
            i += 1;
            break;
        }
        if bytes[i] == b'/' {
            i += 1;
            continue;
        }
        let name_start = i;
        while i < bytes.len() && !matches!(bytes[i], b'=' | b'>' | b'/') && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name = markdown[name_start..i].to_lowercase();
        if name.is_empty() {
            return None;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue; // An attribute with no value.
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let value = attribute_value(bytes, &mut i)?;
        match name.as_str() {
            "src" => source = Some(value),
            "alt" => label = markdown[value].to_owned(),
            _ => {}
        }
    }
    let source = source.filter(|s| !s.is_empty())?;
    Some((
        Found {
            path: markdown[source.clone()].to_owned(),
            label,
            range: source,
            was_bracketed: false,
            is_image: true,
            is_tag: true,
        },
        i,
    ))
}

/// An attribute value, quoted or bare, advancing `i` past it.
fn attribute_value(bytes: &[u8], i: &mut usize) -> Option<Range<usize>> {
    let quote = *bytes.get(*i)?;
    if quote == b'"' || quote == b'\'' {
        let start = *i + 1;
        let end = start + bytes[start..].iter().position(|b| *b == quote)?;
        *i = end + 1;
        return Some(start..end);
    }
    let start = *i;
    while *i < bytes.len() && !bytes[*i].is_ascii_whitespace() && bytes[*i] != b'>' {
        if bytes[*i] == b'/' && bytes.get(*i + 1) == Some(&b'>') {
            break;
        }
        *i += 1;
    }
    (start < *i).then_some(start..*i)
}

/// The `]` that closes the `[` at `open`, allowing nested brackets and
/// escapes, but not a blank line.
fn closing_bracket(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut index = open;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => {
                index += 2;
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            b'\n' if bytes.get(index + 1) == Some(&b'\n') => return None,
            _ => {}
        }
        index += 1;
    }
    None
}

/// Where a link's destination is, given the index of its `(`.
struct Destination {
    range: Range<usize>,
    after: usize,
    was_bracketed: bool,
}

/// Reads a link destination: `(<anything but >>)` or `(path "optional title")`.
fn destination_range(bytes: &[u8], open: usize) -> Option<Destination> {
    let mut index = open + 1;
    if bytes.get(index) == Some(&b'<') {
        let start = index + 1;
        let close = start + bytes.get(start..)?.iter().position(|b| *b == b'>')?;
        let after = close + 1;
        if bytes.get(after) != Some(&b')') {
            return None;
        }
        return Some(Destination { range: start..close, after: after + 1, was_bracketed: true });
    }
    let start = index;
    while index < bytes.len() && !matches!(bytes[index], b')' | b' ' | b'\n' | b'\t') {
        index += 1;
    }
    if index == start {
        return None;
    }
    let mut end = index;
    while end < bytes.len() && bytes[end] != b')' && bytes[end] != b'\n' {
        end += 1;
    }
    if bytes.get(end) != Some(&b')') {
        return None;
    }
    Some(Destination { range: start..index, after: end + 1, was_bracketed: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_links() {
        let found = links("![p](a.png) [f](<my file.pdf>) [w](https://x.y) [d](Page.md) [m](mailto:a@b)");
        let targets: Vec<Target> = found.iter().map(|l| l.target).collect();
        assert_eq!(targets, vec![Target::Picture, Target::File, Target::Web]);
        assert_eq!(found[1].path, "my file.pdf");
    }

    #[test]
    fn finds_img_tags_and_skips_code() {
        let refs = references("<img src=\"x.png\" alt=\"X\"> `![c](c.png)` ![d](d.png \"title\")");
        let paths: Vec<&str> = refs.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["x.png", "d.png"]);
    }

    #[test]
    fn rewrites_with_brackets_when_needed() {
        let out = rewriting("![a](a.png)", |_| Some("res/a b.png".into()));
        assert_eq!(out, "![a](<res/a b.png>)");
    }

    #[test]
    fn escaped_brackets_are_not_links() {
        assert!(links(r"\[x](a.png)").is_empty());
    }
}
