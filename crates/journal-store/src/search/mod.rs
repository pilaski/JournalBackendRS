//! Search helpers: snippets for results, and the system search index.

mod search_snippet;
mod system_index;

pub use search_snippet::SearchSnippet;
pub use system_index::{EntryIndex, IndexCoordinator, IndexPayload, NoEntryIndex, SystemIndexing};
