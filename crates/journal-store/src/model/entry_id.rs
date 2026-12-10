//! Opaque identifiers a backend hands out: entry ids and revisions.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A backend's stable name for one entry.
///
/// Opaque on purpose. Under [`FlatDatedLayout`](crate::FlatDatedLayout) it
/// happens to be the ISO date, and entry-to-entry links (`[[2026-09-09]]`) lean
/// on that -- but only through
/// [`JournalBackend::entry_on`](crate::JournalBackend::entry_on), never by
/// taking this string apart. A backend is free to make it a path, a UUID or a
/// document identifier.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryId(pub String);

impl EntryId {
    /// Wraps a raw identifier.
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// The raw identifier.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a backend believed an entry's content was when it last saw it.
///
/// Every write says which revision it means to replace, and a backend rejects
/// the write if that is no longer the current one. The value is opaque because
/// each backend already has something that serves: modification time and size
/// for a local file, an `ETag` over WebDAV, a blob SHA in Git.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryRevision(pub String);

impl EntryRevision {
    /// Wraps a raw revision.
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// The raw revision.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EntryRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
