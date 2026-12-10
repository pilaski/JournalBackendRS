//! Pages: notes with a title instead of a day.

use async_trait::async_trait;

use super::Result;
use crate::model::{CalendarDate, EntryMetadata, EntryRevision};
use crate::text::util::{char_count, prefix_chars, trim_all, trim_spaces};
use crate::text::SubpageNaming;

/// A page, as a list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalPage {
    /// Its file name, extension included.
    pub name: String,
    /// What the backend knows about its file.
    pub metadata: EntryMetadata,
}

impl JournalPage {
    /// A page named `name`, with no metadata.
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into(), metadata: EntryMetadata::default() }
    }

    /// Its identity: its file name.
    pub fn id(&self) -> &str {
        &self.name
    }

    /// Its title: the file name without its Markdown extension.
    pub fn title(&self) -> &str {
        PageNaming::title(&self.name)
    }
}

/// A page and its text.
#[derive(Clone, Debug, PartialEq)]
pub struct PageDocument {
    /// The page.
    pub page: JournalPage,
    /// Its Markdown.
    pub text: String,
}

/// A backend that keeps pages.
#[async_trait]
pub trait PageStore: Send + Sync {
    /// Every page.
    async fn pages(&self) -> Result<Vec<JournalPage>>;
    /// One page, if it exists.
    async fn page(&self, name: &str) -> Result<Option<PageDocument>>;
    /// Creates a page; fails rather than overwrite one.
    async fn create_page(&self, name: &str, text: &str) -> Result<PageDocument>;
    /// Replaces a page's text, if its revision is still `expecting`.
    async fn write_page(&self, text: &str, name: &str, expecting: Option<&EntryRevision>) -> Result<EntryMetadata>;
    /// Deletes a page.
    async fn delete_page(&self, name: &str) -> Result<()>;
}

/// How page titles and file names map onto each other.
pub struct PageNaming;

impl PageNaming {
    /// The extension written for new pages.
    pub const FILE_EXTENSION: &'static str = "md";
    /// The extensions recognised as pages.
    pub const RECOGNISED_EXTENSIONS: [&'static str; 2] = ["md", "markdown"];
    /// The longest title, in characters.
    pub const LONGEST_TITLE: usize = 120;

    /// The file name for a title, or `None` if the title cannot be one: empty,
    /// too long, holding a path separator or colon, hidden, or a day's date
    /// (which would make it a day).
    pub fn filename(title: &str) -> Option<String> {
        let trimmed = trim_all(title);
        if trimmed.is_empty() || char_count(trimmed) > Self::LONGEST_TITLE {
            return None;
        }
        if trimmed.contains(['/', ':', '\\']) || trimmed.starts_with('.') {
            return None;
        }
        if CalendarDate::parse_iso8601(Self::title(trimmed)).is_some() {
            return None;
        }
        if Self::is_recognised(Self::suffix(trimmed)) {
            return Some(trimmed.to_owned());
        }
        Some(format!("{trimmed}.{}", Self::FILE_EXTENSION))
    }

    /// Makes any text usable as a title: colons, slashes and line breaks
    /// replaced, the subpage separator broken up, leading dots removed, a
    /// date marked as a page, and cut at a word to fit `room` characters.
    pub fn usable_title(text: &str, room: usize) -> String {
        let characters: Vec<char> = text.replace('\n', " ").chars().collect();
        let mut out = String::new();
        for (index, character) in characters.iter().enumerate() {
            match character {
                ':' => {
                    let before = if index > 0 { characters[index - 1] } else { ' ' };
                    let after = characters.get(index + 1).copied().unwrap_or(' ');
                    out.push_str(if before.is_numeric() && after.is_numeric() {
                        "."
                    } else if after == ' ' {
                        " -"
                    } else {
                        "-"
                    });
                }
                '/' | '\\' => out.push('-'),
                '\r' | '\t' => out.push(' '),
                other => out.push(*other),
            }
        }
        let replaced = out.replace(SubpageNaming::SEPARATOR, "_");
        let mut title = trim_all(&replaced).trim_start_matches('.');
        title = trim_spaces(title);
        let mut title = if title.is_empty() { "Untitled".to_owned() } else { title.to_owned() };
        if CalendarDate::parse_iso8601(&title).is_some() {
            title.push_str(" (page)");
        }
        let limit = room.clamp(8, Self::LONGEST_TITLE.max(8));
        if char_count(&title) > limit {
            let mut cut = prefix_chars(&title, limit).to_owned();
            if let Some(space) = cut.rfind(' ') {
                if char_count(&cut[..space]) > limit / 2 {
                    cut.truncate(space);
                }
            }
            title = cut
                .trim_matches(|c: char| crate::text::util::is_inline_space(c) || "-.,;".contains(c))
                .to_owned();
        }
        title
    }

    /// A file name's title: without a recognised extension.
    pub fn title(filename: &str) -> &str {
        match filename.rfind('.') {
            Some(dot) if dot > 0 && Self::is_recognised(&filename[dot + 1..]) => &filename[..dot],
            _ => filename,
        }
    }

    /// Whether a file name is a page: visible, at the top, a Markdown file.
    pub fn is_page(filename: &str) -> bool {
        !filename.starts_with('.') && !filename.contains('/') && Self::is_recognised(Self::suffix(filename))
    }

    fn is_recognised(ext: &str) -> bool {
        let lower = ext.to_lowercase();
        Self::RECOGNISED_EXTENSIONS.contains(&lower.as_str())
    }

    fn suffix(filename: &str) -> &str {
        match filename.rfind('.') {
            Some(dot) if dot > 0 => &filename[dot + 1..],
            _ => "",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filenames() {
        assert_eq!(PageNaming::filename(" Ideas ").as_deref(), Some("Ideas.md"));
        assert_eq!(PageNaming::filename("Notes.markdown").as_deref(), Some("Notes.markdown"));
        assert_eq!(PageNaming::filename("a/b"), None);
        assert_eq!(PageNaming::filename("2026-01-01"), None);
        assert_eq!(PageNaming::title("Ideas.MD"), "Ideas");
        assert!(PageNaming::is_page("x.md") && !PageNaming::is_page(".x.md"));
    }

    #[test]
    fn usable_titles() {
        assert_eq!(PageNaming::usable_title("Meeting: 10:30 a/b", 120), "Meeting - 10.30 a-b");
        assert_eq!(PageNaming::usable_title("2026-01-01", 120), "2026-01-01 (page)");
        assert_eq!(PageNaming::usable_title("..", 120), "Untitled");
        assert_eq!(PageNaming::usable_title("one two three four", 10), "one two");
    }
}
