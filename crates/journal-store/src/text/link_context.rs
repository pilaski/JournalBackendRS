//! Where a note sits, so relative links in it can be resolved and written.

use super::subpages::{PageLink, SubpageNaming};
use super::util::{percent_decode_or_keep, trim_spaces};
use crate::backend::PageNaming;
use crate::model::CalendarDate;

/// The folder a note is in, and where the journal keeps its days and pages.
///
/// Links in Markdown are relative to the file they are written in. A journal
/// whose days live in `Days/` and pages in `Pages/` needs `../Pages/x.md` from
/// a day, and this is the type that knows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LinkContext {
    /// The folder of the note the links are written in.
    pub folder: Vec<String>,
    /// The folder days are kept in.
    pub days_folder: Vec<String>,
    /// The folder pages are kept in.
    pub pages_folder: Vec<String>,
}

impl LinkContext {
    /// A context with everything at the top level.
    pub fn top_level() -> Self {
        Self::default()
    }

    /// The same journal, for a note in `folder`.
    pub fn for_folder(&self, folder: Vec<String>) -> Self {
        Self { folder, ..self.clone() }
    }

    /// The journal-relative path a destination points at, or `None` for
    /// anything that is not a relative file link: a URL, a fragment, an
    /// absolute path, or a path climbing out of the journal.
    pub fn resolve(&self, destination: &str) -> Option<String> {
        let mut text = trim_spaces(destination);
        if text.starts_with('<') && text.ends_with('>') && text.len() >= 2 {
            text = &text[1..text.len() - 1];
        }
        if text.is_empty() || text.starts_with('#') {
            return None;
        }
        if let Some(colon) = text.find(':') {
            if !text[..colon].contains('/') {
                return None; // A scheme: `https:`, `mailto:`, `Journal:`.
            }
        }
        if let Some(hash) = text.find('#') {
            text = &text[..hash];
        }
        let decoded = percent_decode_or_keep(text);
        if decoded.starts_with('/') || decoded.starts_with('~') {
            return None;
        }
        let mut parts = self.folder.clone();
        for component in decoded.split('/').filter(|c| !c.is_empty()) {
            match component {
                "." => continue,
                ".." => {
                    parts.pop()?;
                }
                other => parts.push(other.to_owned()),
            }
        }
        (!parts.is_empty()).then(|| parts.join("/"))
    }

    /// The page a destination links to, if it lands on a page in the folder
    /// such a page is kept in.
    pub fn page_name(&self, destination: &str) -> Option<String> {
        let path = self.resolve(destination)?;
        let mut parts: Vec<&str> = path.split('/').collect();
        let name = parts.pop()?;
        if !PageNaming::is_page(name) || CalendarDate::parse_iso8601(PageNaming::title(name)).is_some() {
            return None;
        }
        let is_day_subpage = SubpageNaming::day(PageNaming::title(name)).is_some();
        let home = if is_day_subpage { &self.days_folder } else { &self.pages_folder };
        (parts == *home).then(|| name.to_owned())
    }

    /// The day a destination links to, if it lands on a day file in the days
    /// folder.
    pub fn day(&self, destination: &str) -> Option<CalendarDate> {
        let path = self.resolve(destination)?;
        let mut parts: Vec<&str> = path.split('/').collect();
        let name = parts.pop()?;
        if parts != self.days_folder || !PageNaming::is_page(name) {
            return None;
        }
        CalendarDate::parse_iso8601(PageNaming::title(name))
    }

    /// A relative destination from this context's folder to a journal path.
    pub fn destination_to(&self, path: &str) -> String {
        let target: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
        let mut common = 0;
        while common < self.folder.len()
            && common + 1 < target.len()
            && self.folder[common] == target[common]
        {
            common += 1;
        }
        let mut steps: Vec<&str> = vec![".."; self.folder.len() - common];
        steps.extend(&target[common.min(target.len())..]);
        steps.join("/")
    }

    /// The journal path of page `name`.
    pub fn path_of_page(&self, name: &str) -> String {
        let is_day_subpage = SubpageNaming::day(PageNaming::title(name)).is_some();
        let folder = if is_day_subpage { &self.days_folder } else { &self.pages_folder };
        let mut parts = folder.clone();
        parts.push(name.to_owned());
        parts.join("/")
    }

    /// The journal path of the day `date`.
    pub fn path_of_day(&self, date: CalendarDate) -> String {
        let mut parts = self.days_folder.clone();
        parts.push(format!("{}.md", date.iso8601()));
        parts.join("/")
    }

    /// A ready-to-write (percent-encoded) destination to page `name`.
    pub fn destination_to_page(&self, name: &str) -> String {
        self.destination_to(&self.path_of_page(name))
            .split('/')
            .map(PageLink::destination)
            .collect::<Vec<_>>()
            .join("/")
    }
}


impl LinkContext {
    /// `text` with its relative links rewritten for a note that moved from
    /// `from` to `to`, following any files in `moved` (old journal path to
    /// new). Links to resources and to Markdown documents are both rewritten;
    /// code is left alone. `None` if nothing changed.
    pub fn relinking(
        text: &str,
        from: &LinkContext,
        to: &LinkContext,
        moved: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        use std::sync::OnceLock;

        use regex::Regex;

        use super::entry_attachments;
        use super::markdown_code;

        let target_of = |resolved: String| moved.get(&resolved).cloned().unwrap_or(resolved);
        let resources = entry_attachments::rewriting_resources(text, |path| {
            let resolved = from.resolve(path)?;
            let destination = to.destination_to(&target_of(resolved));
            (destination != path).then_some(destination)
        });

        static PATTERN: OnceLock<Regex> = OnceLock::new();
        let regex = PATTERN.get_or_init(|| Regex::new(r"(!?\[[^\]\n]*\]\()([^)\s]+)\)").expect("valid pattern"));
        let code = markdown_code::ranges(&resources);
        let mut result = resources.clone();
        let matches: Vec<_> = regex.captures_iter(&resources).collect();
        for captures in matches.iter().rev() {
            let (Some(whole), Some(target)) = (captures.get(0), captures.get(2)) else { continue };
            let written = target.as_str();
            if !entry_attachments::is_markdown_document(written) || markdown_code::contains(&whole.range(), &code) {
                continue;
            }
            let Some(resolved) = from.resolve(written) else { continue };
            let fragment = written.find('#').map_or("", |i| &written[i..]);
            let destination = to
                .destination_to(&target_of(resolved))
                .split('/')
                .map(PageLink::destination)
                .collect::<Vec<_>>()
                .join("/")
                + fragment;
            if destination != written {
                result.replace_range(target.range(), &destination);
            }
        }
        (result != text).then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split() -> LinkContext {
        LinkContext {
            folder: vec!["Days".into()],
            days_folder: vec!["Days".into()],
            pages_folder: vec!["Pages".into()],
        }
    }

    #[test]
    fn resolves_relative_links() {
        let context = split();
        assert_eq!(context.resolve("../Pages/A%20B.md#x").as_deref(), Some("Pages/A B.md"));
        assert_eq!(context.resolve("https://x"), None);
        assert_eq!(context.resolve("../../x.md"), None);
        assert_eq!(context.page_name("../Pages/A.md").as_deref(), Some("A.md"));
        assert_eq!(context.day("2026-01-01.md"), Some(CalendarDate::new(2026, 1, 1)));
    }

    #[test]
    fn writes_relative_destinations() {
        assert_eq!(split().destination_to_page("A B.md"), "../Pages/A%20B.md");
        assert_eq!(split().destination_to("Days/x.md"), "x.md");
    }
}
