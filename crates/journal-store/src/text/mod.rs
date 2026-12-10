//! The text layer: everything read from, or written into, an entry's
//! Markdown.
//!
//! None of this touches storage. It is pure string work, shared by every
//! backend so that a local journal and a remote one cannot come to show
//! different things for the same file.

pub mod entry_attachments;
mod entry_link;
mod entry_preview;
pub mod entry_tags;
pub mod entry_text;
mod journal_link;
mod link_context;
pub mod markdown_code;
mod subpages;
pub mod tag_link_text;
pub mod text_comparison;
pub mod timed_day_merge;
mod timed_entries;
mod timed_note;
pub mod util;

pub use entry_link::EntryLink;
pub use entry_preview::EntryPreview;
pub use journal_link::JournalLink;
pub use link_context::LinkContext;
pub use subpages::{PageLink, PageTree, PageTreeNode, SubpageNaming};
pub use timed_entries::{TimeOfDay, TimedEntries, TimedEntry};
pub use timed_note::TimedNote;

pub(crate) use entry_preview::strip_inline_markup;
pub(crate) use timed_entries::atx_heading;
