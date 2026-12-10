//! # journal-store
//!
//! The storage layer of a Markdown journal: plain Markdown files in a folder
//! or on a server, as journals of days, timed notes and pages.
//!
//! This crate is the abstraction every backend shares:
//!
//! - [`model`] -- days ([`CalendarDate`]), entries and their list rows,
//! - [`backend`] -- the [`JournalBackend`] trait and its optional abilities
//!   (pages, attachments, journal settings, sync), the settings schema a
//!   backend publishes about itself, and the [`BackendRegistry`] that turns a
//!   configuration into a backend,
//! - [`text`] -- everything read from or written into an entry's Markdown:
//!   previews, tags, links, timed notes, subpages,
//! - [`search`] -- result snippets and the system search index,
//! - [`configuration`] -- where the app keeps its journals and credentials.
//!
//! Backends live in their own crates (`journal-store-local-folder`,
//! `journal-store-webdav`) and depend on this one, never the other way round.
//!
//! It is a port of the Swift package *JournalBackendKit*; file formats on
//! disk (Markdown, `.journal.json`, `.repository.json`) are shared with it
//! byte for byte, so the Swift apps and a Rust program can work on the same
//! journal.

#![warn(missing_docs)]

pub mod backend;
pub mod configuration;
pub mod model;
pub mod library;
pub mod search;
pub mod swift_json;
pub mod text;

pub use backend::{
    BackendCapabilities, BackendChange, BackendDescriptor, BackendKind, BackendRegistry, BackendSettings, EntryQuery,
    FlatDatedLayout, JournalBackend, JournalBackendType, JournalStoreError, Result, SaveIntent,
};
pub use model::{CalendarDate, EntryDigest, EntryDigestCache, EntryId, EntryMetadata, EntryRevision, EntrySummary, JournalEntry, PublishState};
