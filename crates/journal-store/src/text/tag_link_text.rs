//! Tags written as links: `[#tag](tag:tag)`.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use super::util::{percent_decode_or_keep, percent_encode_path, trim_spaces};

/// The URL scheme of a tag link.
pub const SCHEME: &str = "tag";

/// The Markdown for a link to `tag`; with `as_card`, an image-style link
/// (`![#tag](tag:tag)`) that an editor can show as a card.
pub fn markdown(tag: &str, as_card: bool) -> String {
    let encoded = percent_encode_path(tag);
    format!("{}[#{tag}]({SCHEME}:{encoded})", if as_card { "!" } else { "" })
}

/// The tag a `tag:` destination names, or `None` for any other destination.
pub fn tag(destination: &str) -> Option<String> {
    let trimmed = trim_spaces(destination);
    let prefix = format!("{SCHEME}:");
    if !trimmed.to_lowercase().starts_with(&prefix) {
        return None;
    }
    let rest = trimmed[prefix.len()..].trim_matches('#');
    let tag = percent_decode_or_keep(rest);
    (!tag.is_empty()).then_some(tag)
}

/// The tags linked to in `text`, each once, in order.
pub fn tags(text: &str) -> Vec<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let regex = PATTERN.get_or_init(|| Regex::new(r"(?i)\]\(\s*tag:([^)\s]+)\s*\)").expect("valid pattern"));
    let mut seen = HashSet::new();
    regex
        .captures_iter(text)
        .filter_map(|c| tag(&format!("tag:{}", &c[1])))
        .filter(|t| seen.insert(t.to_lowercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        assert_eq!(markdown("my tag", false), "[#my tag](tag:my%20tag)");
        assert_eq!(tag("tag:my%20tag").as_deref(), Some("my tag"));
        assert_eq!(tags("[#a](tag:a) [#A](TAG:A) [#b](tag:b)"), vec!["a", "b"]);
    }
}
