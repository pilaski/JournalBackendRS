//! Subpages (`Parent___Child`), the page tree, and links to pages.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::link_context::LinkContext;
use super::markdown_code;
use super::util::{percent_decode_or_keep, percent_encode_except, standard_compare, trim_all};
use crate::backend::{JournalPage, PageNaming};
use crate::model::CalendarDate;

/// How a subpage's title names its parent: `Parent___Child`.
///
/// Three underscores, because a file name can hold them everywhere and people
/// almost never type them. A page whose root is a day (`2026-09-09___Notes`)
/// is a day's subpage and lives with the days.
pub struct SubpageNaming;

impl SubpageNaming {
    /// The separator between a parent and a child title.
    pub const SEPARATOR: &'static str = "___";

    /// The parent's title, or `None` for a top-level page.
    pub fn parent(title: &str) -> Option<&str> {
        let index = title.rfind(Self::SEPARATOR)?;
        let parent = &title[..index];
        (!parent.is_empty()).then_some(parent)
    }

    /// The last part of a title: the child's own name.
    pub fn leaf(title: &str) -> &str {
        match title.rfind(Self::SEPARATOR) {
            Some(index) => &title[index + Self::SEPARATOR.len()..],
            None => title,
        }
    }

    /// The title of `child` under `parent`, or `None` if either cannot be used.
    pub fn title(child: &str, parent: &str) -> Option<String> {
        let trimmed = trim_all(child);
        if trimmed.is_empty() || trimmed.contains(Self::SEPARATOR) || parent.is_empty() {
            return None;
        }
        Some(format!("{parent}{}{trimmed}", Self::SEPARATOR))
    }

    /// Whether `title` is somewhere under `ancestor`.
    pub fn is_descendant(title: &str, ancestor: &str) -> bool {
        title.starts_with(&format!("{ancestor}{}", Self::SEPARATOR))
    }

    /// The day a title's root names, for a day's subpage.
    pub fn day(title: &str) -> Option<CalendarDate> {
        let root = title.split(Self::SEPARATOR).next().unwrap_or(title);
        CalendarDate::parse_iso8601(root)
    }
}

/// One node of the page tree: a title path, and the page there if one exists
/// (an intermediate node may have none).
#[derive(Clone, Debug, PartialEq)]
pub struct PageTreeNode {
    /// The full title down to this node.
    pub path: String,
    /// This node's own part of the title.
    pub label: String,
    /// The page at this node, if there is one.
    pub page: Option<JournalPage>,
    /// The day a top-level node names.
    pub date: Option<CalendarDate>,
    /// The nodes below, sorted.
    pub children: Vec<PageTreeNode>,
}

/// Builds the tree pages make by their titles.
pub struct PageTree;

impl PageTree {
    /// The tree of `pages`. Days come first, newest first; then other titles
    /// in Finder order.
    pub fn build(pages: &[JournalPage]) -> Vec<PageTreeNode> {
        #[derive(Default)]
        struct Node {
            page: Option<JournalPage>,
            children: BTreeMap<String, Node>,
        }
        let mut root = Node::default();
        for page in pages {
            let mut node = &mut root;
            for part in page.title().split(SubpageNaming::SEPARATOR) {
                node = node.children.entry(part.to_owned()).or_default();
            }
            node.page = Some(page.clone());
        }
        fn nodes(node: &Node, prefix: Option<&str>) -> Vec<PageTreeNode> {
            let mut result: Vec<PageTreeNode> = node
                .children
                .iter()
                .map(|(label, child)| {
                    let path = match prefix {
                        Some(p) => format!("{p}{}{label}", SubpageNaming::SEPARATOR),
                        None => label.clone(),
                    };
                    PageTreeNode {
                        children: nodes(child, Some(&path)),
                        date: if prefix.is_none() { CalendarDate::parse_iso8601(label) } else { None },
                        page: child.page.clone(),
                        label: label.clone(),
                        path,
                    }
                })
                .collect();
            result.sort_by(|l, r| match (l.date, r.date) {
                (Some(a), Some(b)) => b.cmp(&a),
                (None, Some(_)) => std::cmp::Ordering::Less,
                (Some(_), None) => std::cmp::Ordering::Greater,
                (None, None) => standard_compare(&l.label, &r.label),
            });
            result
        }
        nodes(&root, None)
    }
}

/// A Markdown link to a page in the same journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLink {
    /// The page's file name.
    pub name: String,
    /// The link's text.
    pub text: String,
    /// Whether the link is written as an image (`![…](…)`), which an editor
    /// shows as a card.
    pub is_card: bool,
    /// The byte range of the whole link.
    pub range: Range<usize>,
}

impl PageLink {
    /// A file name as a link destination: percent-encoded for a URL path, and
    /// with parentheses encoded too, since a bare `)` ends a Markdown link.
    pub fn destination(name: &str) -> String {
        percent_encode_except(name, |b| {
            b.is_ascii_alphanumeric() || b"-._~!$&'*+,;=:@/".contains(&b)
        })
    }

    /// The Markdown for a link to page `name`, from a note in `context`.
    pub fn markdown(name: &str, text: &str, as_card: bool, context: &LinkContext) -> String {
        let label = text.replace(']', "");
        format!("{}[{label}]({})", if as_card { "!" } else { "" }, context.destination_to_page(name))
    }

    /// The page a top-level destination names, or `None`.
    pub fn page_name_from_destination(destination: &str) -> Option<String> {
        let decoded = percent_decode_or_keep(destination);
        let usable = !decoded.is_empty()
            && !decoded.contains('/')
            && !decoded.contains(':')
            && !decoded.starts_with('#')
            && PageNaming::is_page(&decoded)
            && CalendarDate::parse_iso8601(PageNaming::title(&decoded)).is_none();
        usable.then_some(decoded)
    }

    /// Every page link in `markdown` outside code.
    pub fn links(markdown: &str, context: &LinkContext) -> Vec<PageLink> {
        static PATTERN: OnceLock<Regex> = OnceLock::new();
        let regex = PATTERN.get_or_init(|| Regex::new(r"(!?)\[([^\]\n]*)\]\(([^)\s]+)\)").expect("valid pattern"));
        let code = markdown_code::ranges(markdown);
        regex
            .captures_iter(markdown)
            .filter_map(|c| {
                let whole = c.get(0)?;
                let name = context.page_name(&c[3])?;
                if markdown_code::contains(&whole.range(), &code) {
                    return None;
                }
                Some(PageLink {
                    name,
                    text: c[2].to_owned(),
                    is_card: !c[1].is_empty(),
                    range: whole.range(),
                })
            })
            .collect()
    }

    /// `markdown` with links to renamed pages pointing at their new names, or
    /// `None` if nothing changed.
    pub fn rewriting(markdown: &str, renames: &HashMap<String, String>, context: &LinkContext) -> Option<String> {
        rewriting_links(markdown, context, |link| {
            renames.get(&link.name).map(|new| Self::markdown(new, &link.text, link.is_card, context))
        })
    }

    /// `markdown` with page links shown as cards (or not), for the pages in
    /// `names` (or all of them), or `None` if nothing changed.
    pub fn setting_cards(
        as_card: bool,
        markdown: &str,
        names: Option<&HashSet<String>>,
        context: &LinkContext,
    ) -> Option<String> {
        rewriting_links(markdown, context, |link| {
            let wanted = names.map_or(true, |n| n.contains(&link.name));
            (link.is_card != as_card && wanted).then(|| Self::markdown(&link.name, &link.text, as_card, context))
        })
    }
}

/// Replaces each page link `replacement` has a new text for, back to front so
/// earlier ranges stay valid.
fn rewriting_links(
    markdown: &str,
    context: &LinkContext,
    replacement: impl Fn(&PageLink) -> Option<String>,
) -> Option<String> {
    let mut text = markdown.to_owned();
    let mut changed = false;
    for link in PageLink::links(markdown, context).iter().rev() {
        if let Some(new) = replacement(link) {
            text.replace_range(link.range.clone(), &new);
            changed = true;
        }
    }
    changed.then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn naming() {
        assert_eq!(SubpageNaming::parent("A___B___C"), Some("A___B"));
        assert_eq!(SubpageNaming::leaf("A___B___C"), "C");
        assert_eq!(SubpageNaming::title(" C ", "A").as_deref(), Some("A___C"));
        assert_eq!(SubpageNaming::day("2026-09-09___Notes"), Some(CalendarDate::new(2026, 9, 9)));
    }

    #[test]
    fn tree_puts_titles_before_days_and_days_newest_first() {
        let pages: Vec<JournalPage> = ["b.md", "2026-01-01___x.md", "a___c.md", "2026-02-01___y.md"]
            .iter()
            .map(|n| JournalPage::new(*n))
            .collect();
        let tree = PageTree::build(&pages);
        let labels: Vec<&str> = tree.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, vec!["a", "b", "2026-02-01", "2026-01-01"]);
        assert_eq!(tree[0].children[0].path, "a___c");
    }

    #[test]
    fn renames_page_links_outside_code() {
        let mut renames = HashMap::new();
        renames.insert("Old.md".to_owned(), "New Page.md".to_owned());
        let text = "[x](Old.md) `[y](Old.md)`";
        let out = PageLink::rewriting(text, &renames, &LinkContext::default()).unwrap();
        assert_eq!(out, "[x](New%20Page.md) `[y](Old.md)`");
    }
}
