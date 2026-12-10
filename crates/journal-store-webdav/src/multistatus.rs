//! Reading a WebDAV `PROPFIND` answer (`207 Multi-Status`).
//!
//! Only the few properties a journal needs are read: whether a resource is
//! a folder, its ETag, its modification date and its size. Namespace
//! prefixes are ignored (servers use `d:`, `D:` or none), exactly as the
//! Swift parser does with `shouldProcessNamespaces = false`.

use chrono::{DateTime, Utc};
use journal_store::{JournalStoreError, Result};
use quick_xml::events::Event;
use quick_xml::Reader;

/// One resource of a WebDAV listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DavResource {
    /// Its address as the server wrote it: usually an absolute path, with
    /// percent escapes; sometimes a whole URL.
    pub href: String,
    /// Whether it is a folder (a WebDAV collection).
    pub is_collection: bool,
    /// Its ETag, without quotes or a weak marker.
    pub etag: Option<String>,
    /// When it last changed.
    pub last_modified: Option<DateTime<Utc>>,
    /// Its size in bytes.
    pub content_length: Option<u64>,
}

impl DavResource {
    /// A resource at `href`, with nothing else known.
    pub fn new(href: impl Into<String>) -> Self {
        Self { href: href.into(), ..Self::default() }
    }
}

/// Reads a multistatus document into its resources.
///
/// Fails when the document is not well-formed XML or its root element is
/// not `multistatus`. Responses without an `href` are skipped.
pub fn parse(data: &[u8]) -> Result<Vec<DavResource>> {
    let invalid = || JournalStoreError::StorageFailure("The server's response was not a valid WebDAV listing.".to_owned());
    let mut reader = Reader::from_reader(data);
    let mut buffer = Vec::new();
    let mut resources = Vec::new();
    let mut root: Option<String> = None;
    let mut current: Option<DavResource> = None;
    let mut text = String::new();
    let mut resource_type_depth = 0usize;

    loop {
        let event = reader.read_event_into(&mut buffer).map_err(|_| invalid())?;
        match event {
            Event::Start(ref element) | Event::Empty(ref element) => {
                let is_empty = matches!(event, Event::Empty(_));
                let name = String::from_utf8_lossy(element.local_name().as_ref()).to_lowercase();
                text.clear();
                root.get_or_insert_with(|| name.clone());
                match name.as_str() {
                    "response" if !is_empty => current = Some(DavResource::default()),
                    "resourcetype" if !is_empty => resource_type_depth += 1,
                    "collection" if resource_type_depth > 0 => {
                        if let Some(resource) = current.as_mut() {
                            resource.is_collection = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(ref content) => {
                let decoded = content.decode().map_err(|_| invalid())?;
                text.push_str(&decoded);
            }
            Event::CData(ref content) => text.push_str(&String::from_utf8_lossy(content.as_ref())),
            Event::GeneralRef(ref reference) => {
                if let Ok(Some(character)) = reference.resolve_char_ref() {
                    text.push(character);
                } else {
                    let name = String::from_utf8_lossy(reference.as_ref()).into_owned();
                    match quick_xml::escape::resolve_predefined_entity(&name) {
                        Some(resolved) => text.push_str(resolved),
                        None => return Err(invalid()),
                    }
                }
            }
            Event::End(ref element) => {
                let name = String::from_utf8_lossy(element.local_name().as_ref()).to_lowercase();
                let value = text.trim().to_owned();
                match name.as_str() {
                    "response" => {
                        if let Some(finished) = current.take().filter(|r| !r.href.is_empty()) {
                            resources.push(finished);
                        }
                    }
                    "resourcetype" => resource_type_depth = resource_type_depth.saturating_sub(1),
                    "href" => {
                        if let Some(resource) = current.as_mut().filter(|r| r.href.is_empty()) {
                            resource.href = value;
                        }
                    }
                    "getetag" => {
                        if let Some(resource) = current.as_mut() {
                            resource.etag = normalised_etag(&value);
                        }
                    }
                    "getlastmodified" => {
                        if let Some(resource) = current.as_mut() {
                            resource.last_modified = parse_http_date(&value);
                        }
                    }
                    "getcontentlength" => {
                        if let Some(resource) = current.as_mut() {
                            resource.content_length = value.parse().ok();
                        }
                    }
                    _ => {}
                }
                text.clear();
            }
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }

    if root.as_deref() != Some("multistatus") {
        return Err(invalid());
    }
    Ok(resources)
}

/// An ETag without its quotes or weak marker (`W/"abc"` → `abc`); `None`
/// when nothing is left.
pub fn normalised_etag(raw: &str) -> Option<String> {
    let mut value = raw.trim();
    if value.starts_with("W/") || value.starts_with("w/") {
        value = &value[2..];
    }
    let value = value.strip_prefix('"').unwrap_or(value);
    let value = value.strip_suffix('"').unwrap_or(value);
    (!value.is_empty()).then(|| value.to_owned())
}

/// An HTTP date (`Tue, 15 Nov 1994 08:12:31 GMT`).
pub fn parse_http_date(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc2822(raw.trim()).ok().map(|d| d.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/Journal/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/Journal/2026-09-09.md</d:href>
    <d:propstat><d:prop>
      <d:resourcetype/>
      <d:getetag>"abc123"</d:getetag>
      <d:getlastmodified>Wed, 09 Sep 2026 10:00:00 GMT</d:getlastmodified>
      <d:getcontentlength>42</d:getcontentlength>
    </d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/Journal/Tom%20&amp;%20Jerry.md</d:href>
    <d:propstat><d:prop><d:getetag>W/"weak"</d:getetag></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;

    #[test]
    fn reads_a_listing() {
        let resources = parse(LISTING.as_bytes()).unwrap();
        assert_eq!(resources.len(), 3);
        assert!(resources[0].is_collection);
        assert_eq!(resources[1].href, "/dav/Journal/2026-09-09.md");
        assert!(!resources[1].is_collection);
        assert_eq!(resources[1].etag.as_deref(), Some("abc123"));
        assert_eq!(resources[1].content_length, Some(42));
        assert_eq!(resources[1].last_modified.unwrap().to_rfc3339(), "2026-09-09T10:00:00+00:00");
        assert_eq!(resources[2].href, "/dav/Journal/Tom%20&%20Jerry.md");
        assert_eq!(resources[2].etag.as_deref(), Some("weak"));
    }

    #[test]
    fn refuses_what_is_not_a_listing() {
        assert!(parse(b"<html><body>Login</body></html>").is_err());
        assert!(parse(b"not xml <<<").is_err());
    }

    #[test]
    fn normalises_etags() {
        assert_eq!(normalised_etag(" \"x\" ").as_deref(), Some("x"));
        assert_eq!(normalised_etag("W/\"x\"").as_deref(), Some("x"));
        assert_eq!(normalised_etag("\"\""), None);
    }
}
