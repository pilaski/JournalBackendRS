//! A full-text search index for the journal, on [tantivy].
//!
//! The Swift app hands its entries to Spotlight (Core Spotlight), which both
//! makes them findable from the system's search and answers the app's own
//! searches quickly. Spotlight is Apple-only; the core crate keeps the
//! platform-neutral part behind the [`EntryIndex`] trait. This crate is an
//! [`EntryIndex`] that works everywhere: a small on-disk (or in-memory)
//! tantivy index that the library's search consults before falling back to
//! scanning previews.
//!
//! It is *not* visible to the operating system's search, so on its own it
//! covers the "fast in-app search" half of what Spotlight does. An app that
//! wants both can index into this and the platform's index.
//!
//! ```no_run
//! use std::sync::Arc;
//! use journal_store::library::LibraryOptions;
//! use journal_store_tantivy::TantivyEntryIndex;
//!
//! let index = TantivyEntryIndex::open("/path/to/app-data/SearchIndex")?;
//! let options = LibraryOptions { index: Arc::new(index), ..LibraryOptions::default() };
//! # Ok::<(), journal_store::JournalStoreError>(())
//! ```
//!
//! # What a search matches
//!
//! Every word of the search must appear in the entry's title, text or tags,
//! each as the start of a word: `walk` finds "walking", `café` and `cafe`
//! find each other (case and accents are folded). There are no stemmers or
//! stop-word lists, as a journal is in whatever language its writer uses.
//!
//! # Privacy
//!
//! With [`SystemIndexing::FullText`](journal_store::search::SystemIndexing),
//! the index holds the entries' text, unencrypted, in the folder it is
//! opened in. Keep that folder inside the app's own data (not in the journal
//! folder, which may be synced elsewhere). The library empties the index
//! whenever the setting shows less than before.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use journal_store::backend::Result;
use journal_store::search::{EntryIndex, IndexPayload, SystemIndexing};
use journal_store::{CalendarDate, JournalStoreError};
use tantivy::collector::DocSetCollector;
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, FuzzyTermQuery, Occur, Query};
use tantivy::schema::{Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, STORED, STRING};
use tantivy::tokenizer::{AsciiFoldingFilter, LowerCaser, RemoveLongFilter, SimpleTokenizer, TextAnalyzer, TokenStream};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

/// The name the folding tokenizer is registered under.
const TOKENIZER: &str = "journal";

/// Memory the writer may use before it flushes a segment. Tantivy's minimum;
/// journal entries are small, and a phone should not spend more.
const WRITER_MEMORY: usize = 15_000_000;

/// The index's fields.
#[derive(Clone, Copy)]
struct Fields {
    /// `entry:<date>`: stored, matched exactly (to replace and remove).
    identifier: Field,
    title: Field,
    body: Field,
    keywords: Field,
}

impl Fields {
    fn schema() -> (Schema, Fields) {
        let mut builder = Schema::builder();
        let text = TextOptions::default()
            .set_indexing_options(TextFieldIndexing::default().set_tokenizer(TOKENIZER).set_index_option(IndexRecordOption::WithFreqsAndPositions));
        let fields = Fields {
            identifier: builder.add_text_field("identifier", STRING | STORED),
            title: builder.add_text_field("title", text.clone()),
            body: builder.add_text_field("body", text.clone()),
            keywords: builder.add_text_field("keywords", text),
        };
        (builder.build(), fields)
    }

    /// The fields a search looks in.
    fn searched(&self) -> [Field; 3] {
        [self.title, self.body, self.keywords]
    }
}

/// Everything about one open index. Its calls block (on disk I/O), so they
/// run on tokio's blocking pool.
struct Inner {
    index: Index,
    reader: IndexReader,
    /// One writer per index (tantivy holds a lock file for it).
    writer: Mutex<IndexWriter>,
    fields: Fields,
}

/// An [`EntryIndex`] kept in a tantivy index.
///
/// Cheap to clone: clones share one index.
#[derive(Clone)]
pub struct TantivyEntryIndex {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TantivyEntryIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TantivyEntryIndex").finish_non_exhaustive()
    }
}

impl TantivyEntryIndex {
    /// Opens the index in `folder`, creating the folder and the index if
    /// needed. Only one process may have an index open at a time.
    pub fn open(folder: impl AsRef<Path>) -> Result<Self> {
        let folder = folder.as_ref();
        std::fs::create_dir_all(folder).map_err(|error| failure("create the search index folder", error))?;
        let directory = MmapDirectory::open(folder).map_err(|error| failure("open the search index", error))?;
        let (schema, fields) = Fields::schema();
        let index = Index::open_or_create(directory, schema).map_err(|error| failure("open the search index", error))?;
        Self::over(index, fields)
    }

    /// An index in memory, for tests and for apps that rebuild it each launch.
    pub fn in_memory() -> Result<Self> {
        let (schema, fields) = Fields::schema();
        Self::over(Index::create_in_ram(schema), fields)
    }

    fn over(index: Index, fields: Fields) -> Result<Self> {
        let analyzer = TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(64))
            .filter(LowerCaser)
            .filter(AsciiFoldingFilter)
            .build();
        index.tokenizers().register(TOKENIZER, analyzer);
        let writer = index.writer_with_num_threads(1, WRITER_MEMORY).map_err(|error| failure("open the search index for writing", error))?;
        // Reloaded by hand after each commit, so a search right after an
        // update sees it.
        let reader = index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into().map_err(|error| failure("read the search index", error))?;
        Ok(Self { inner: Arc::new(Inner { index, reader, writer: Mutex::new(writer), fields }) })
    }

    /// Runs `work` on the blocking pool.
    async fn blocking<T: Send + 'static>(&self, work: impl FnOnce(&Inner) -> Result<T> + Send + 'static) -> Result<T> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || work(&inner))
            .await
            .map_err(|error| JournalStoreError::StorageFailure(format!("The search index stopped unexpectedly ({error}).")))?
    }
}

impl Inner {
    fn writer(&self) -> std::sync::MutexGuard<'_, IndexWriter> {
        self.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Commits what the writer holds and makes it searchable.
    fn commit(&self, writer: &mut IndexWriter) -> Result<()> {
        writer.commit().map_err(|error| failure("save the search index", error))?;
        self.reader.reload().map_err(|error| failure("read the search index", error))
    }

    /// The words of `text`, as the index stores them.
    fn words(&self, text: &str) -> Vec<String> {
        let Some(mut analyzer) = self.index.tokenizers().get(TOKENIZER) else { return Vec::new() };
        let mut stream = analyzer.token_stream(text);
        let mut words = Vec::new();
        while stream.advance() {
            words.push(stream.token().text.clone());
        }
        words
    }

    /// Every word must start a word in one of the searched fields.
    fn query(&self, text: &str) -> Option<Box<dyn Query>> {
        let words = self.words(text);
        if words.is_empty() {
            return None;
        }
        let each_word = words
            .iter()
            .map(|word| {
                let anywhere: Vec<Box<dyn Query>> = self
                    .fields
                    .searched()
                    .into_iter()
                    .map(|field| Box::new(FuzzyTermQuery::new_prefix(Term::from_field_text(field, word), 0, false)) as Box<dyn Query>)
                    .collect();
                (Occur::Must, Box::new(BooleanQuery::union(anywhere)) as Box<dyn Query>)
            })
            .collect();
        Some(Box::new(BooleanQuery::new(each_word)))
    }
}

#[async_trait]
impl EntryIndex for TantivyEntryIndex {
    async fn index(&self, payloads: Vec<IndexPayload>) -> Result<()> {
        if payloads.is_empty() {
            return Ok(());
        }
        self.blocking(move |inner| {
            let fields = inner.fields;
            let mut writer = inner.writer();
            for payload in payloads {
                writer.delete_term(Term::from_field_text(fields.identifier, &payload.identifier));
                let mut document = TantivyDocument::default();
                document.add_text(fields.identifier, &payload.identifier);
                document.add_text(fields.title, &payload.title);
                if let Some(body) = &payload.body {
                    document.add_text(fields.body, body);
                }
                for keyword in &payload.keywords {
                    document.add_text(fields.keywords, keyword);
                }
                writer.add_document(document).map_err(|error| failure("add to the search index", error))?;
            }
            inner.commit(&mut writer)
        })
        .await
    }

    async fn remove(&self, identifiers: Vec<String>) -> Result<()> {
        if identifiers.is_empty() {
            return Ok(());
        }
        self.blocking(move |inner| {
            let mut writer = inner.writer();
            for identifier in &identifiers {
                writer.delete_term(Term::from_field_text(inner.fields.identifier, identifier));
            }
            inner.commit(&mut writer)
        })
        .await
    }

    async fn remove_all(&self) -> Result<()> {
        self.blocking(|inner| {
            let mut writer = inner.writer();
            writer.delete_all_documents().map_err(|error| failure("empty the search index", error))?;
            inner.commit(&mut writer)
        })
        .await
    }

    async fn search(&self, text: &str) -> Result<Option<Vec<CalendarDate>>> {
        let text = text.to_owned();
        self.blocking(move |inner| {
            // Nothing searchable in the text (punctuation only): let the
            // library scan instead.
            let Some(query) = inner.query(&text) else { return Ok(None) };
            let searcher = inner.reader.searcher();
            let found = searcher.search(&query, &DocSetCollector).map_err(|error| failure("search", error))?;
            let mut dates = BTreeSet::new();
            for address in found {
                let document: TantivyDocument = searcher.doc(address).map_err(|error| failure("read the search index", error))?;
                let identifier = document.get_first(inner.fields.identifier).and_then(|value| value.as_str());
                if let Some(date) = identifier.and_then(SystemIndexing::date_for_identifier) {
                    dates.insert(date);
                }
            }
            tracing::debug!(found = dates.len(), "searched the full-text index");
            Ok(Some(dates.into_iter().rev().collect()))
        })
        .await
    }
}

/// A tantivy error as the core's error.
fn failure(action: &str, error: impl std::fmt::Display) -> JournalStoreError {
    JournalStoreError::StorageFailure(format!("Could not {action} ({error})."))
}
