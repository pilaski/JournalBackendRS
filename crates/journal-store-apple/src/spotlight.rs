//! The system's Spotlight index: the Swift `CoreSpotlightIndex`, over objc2.
//!
//! Deliberately thin, as in Swift: what is written was decided by
//! `SystemIndexing::payload` in the core; this only hands it over.
//!
//! Core Spotlight's objects are not `Send`, and the trait's futures must be.
//! So no object is kept between calls (the default index is fetched each
//! time; it is a handle onto a system service), and every object is dropped
//! before the call waits for Spotlight's completion handler.

use std::collections::BTreeSet;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use block2::RcBlock;
use journal_store::backend::Result;
use journal_store::search::{EntryIndex, IndexPayload, SystemIndexing};
use journal_store::{CalendarDate, JournalStoreError};
use objc2::rc::Retained;
use objc2::AllocAnyThread;
use objc2_core_spotlight::{CSSearchQuery, CSSearchQueryContext, CSSearchableIndex, CSSearchableItem, CSSearchableItemAttributeSet};
use objc2_foundation::{NSArray, NSDate, NSError, NSString};
use objc2_uniform_type_identifiers::UTTypePlainText;
use tokio::sync::oneshot;

/// The [`EntryIndex`] over the system's Spotlight index.
///
/// Items go into the default index, in [`SystemIndexing::DOMAIN`]. Whatever
/// is indexed shows up in the user's system-wide Spotlight, which is why the
/// library's setting that feeds this is off by default.
#[derive(Clone, Copy, Debug, Default)]
pub struct SpotlightEntryIndex;

impl SpotlightEntryIndex {
    /// Whether this device accepts anything at all (false when the user has
    /// turned Siri & Search off for this app, among other cases). Worth
    /// asking before offering the setting.
    pub fn is_available() -> bool {
        // SAFETY: a class method without arguments.
        unsafe { CSSearchableIndex::isIndexingAvailable() }
    }
}

/// What a completion handler reports: success, or the error's description.
type Outcome = oneshot::Receiver<std::result::Result<(), String>>;

/// A completion handler as a future: the block, and its receiving end.
fn completion() -> (RcBlock<dyn Fn(*mut NSError)>, Outcome) {
    let (sender, receiver) = oneshot::channel();
    let sender = Mutex::new(Some(sender));
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: Spotlight passes nil or a valid error.
        let outcome = match unsafe { error.as_ref() } {
            Some(error) => Err(error.localizedDescription().to_string()),
            None => Ok(()),
        };
        if let Some(sender) = sender.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let _ = sender.send(outcome);
        }
    });
    (block, receiver)
}

/// Waits for a completion handler's outcome.
async fn finished(receiver: Outcome, action: &str) -> Result<()> {
    match receiver.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(JournalStoreError::storage(format!("Spotlight could not {action}: {reason}"))),
        Err(_) => Err(JournalStoreError::storage(format!("Spotlight did not finish trying to {action}."))),
    }
}

fn strings(values: &[String]) -> Retained<NSArray<NSString>> {
    let strings: Vec<Retained<NSString>> = values.iter().map(|value| NSString::from_str(value)).collect();
    NSArray::from_retained_slice(&strings)
}

/// One payload as a searchable item.
fn item(payload: &IndexPayload) -> Retained<CSSearchableItem> {
    // SAFETY: plain property setters on objects created here.
    unsafe {
        let attributes = CSSearchableItemAttributeSet::initWithContentType(CSSearchableItemAttributeSet::alloc(), UTTypePlainText);
        let title = NSString::from_str(&payload.title);
        attributes.setTitle(Some(&title));
        attributes.setDisplayName(Some(&title));
        attributes.setContentDescription(payload.body.as_deref().map(NSString::from_str).as_deref());
        if !payload.keywords.is_empty() {
            attributes.setKeywords(Some(&strings(&payload.keywords)));
        }
        if let Some(date) = payload.date {
            let seconds = date.timestamp() as f64 + f64::from(date.timestamp_subsec_millis()) / 1000.0;
            attributes.setContentCreationDate(Some(&NSDate::dateWithTimeIntervalSince1970(seconds)));
        }
        CSSearchableItem::initWithUniqueIdentifier_domainIdentifier_attributeSet(
            CSSearchableItem::alloc(),
            Some(&NSString::from_str(&payload.identifier)),
            Some(&NSString::from_str(&payload.domain)),
            &attributes,
        )
    }
}

/// Core Spotlight's query language, not a plain search term: `*text*cd` is
/// "contains, case- and diacritic-insensitive". Quotes and backslashes are
/// escaped so what someone typed stays a literal.
fn query_string(text: &str) -> String {
    let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
    format!("(title == \"*{escaped}*\"cd) || (contentDescription == \"*{escaped}*\"cd)")
}

/// Keeps a running query alive until it completes.
struct RunningQuery(#[allow(dead_code)] Retained<CSSearchQuery>);

// SAFETY: the query is only released through this wrapper (after its
// completion handler ran); it is never messaged from another thread, and
// releasing an Objective-C object is thread-safe.
unsafe impl Send for RunningQuery {}

#[async_trait]
impl EntryIndex for SpotlightEntryIndex {
    async fn index(&self, payloads: Vec<IndexPayload>) -> Result<()> {
        if payloads.is_empty() {
            return Ok(());
        }
        let receiver = {
            let items: Vec<Retained<CSSearchableItem>> = payloads.iter().map(item).collect();
            let items = NSArray::from_retained_slice(&items);
            let (done, receiver) = completion();
            // SAFETY: the block is retained by Spotlight until it is called.
            unsafe { CSSearchableIndex::defaultSearchableIndex().indexSearchableItems_completionHandler(&items, Some(&done)) };
            receiver
        };
        finished(receiver, "index entries").await
    }

    async fn remove(&self, identifiers: Vec<String>) -> Result<()> {
        if identifiers.is_empty() {
            return Ok(());
        }
        let receiver = {
            let (done, receiver) = completion();
            // SAFETY: as above.
            unsafe {
                CSSearchableIndex::defaultSearchableIndex()
                    .deleteSearchableItemsWithIdentifiers_completionHandler(&strings(&identifiers), Some(&done));
            }
            receiver
        };
        finished(receiver, "remove entries").await
    }

    async fn remove_all(&self) -> Result<()> {
        // By domain rather than everything: the domain is this app's own,
        // and a blanket delete is a wider promise than the setting makes.
        let receiver = {
            let (done, receiver) = completion();
            // SAFETY: as above.
            unsafe {
                CSSearchableIndex::defaultSearchableIndex().deleteSearchableItemsWithDomainIdentifiers_completionHandler(
                    &strings(&[SystemIndexing::DOMAIN.to_owned()]),
                    Some(&done),
                );
            }
            receiver
        };
        finished(receiver, "remove entries").await
    }

    async fn search(&self, text: &str) -> Result<Option<Vec<CalendarDate>>> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(Some(Vec::new()));
        }
        // The found-items handler may be called several times: results add up.
        let collected: Arc<Mutex<BTreeSet<CalendarDate>>> = Arc::default();
        let (running, receiver) = {
            let found = collected.clone();
            let found_items = RcBlock::new(move |items: NonNull<NSArray<CSSearchableItem>>| {
                // SAFETY: Spotlight passes a valid array for the call's span.
                let items = unsafe { items.as_ref() };
                let mut found = found.lock().unwrap_or_else(|p| p.into_inner());
                for item in items.iter() {
                    // SAFETY: a plain property getter.
                    let identifier = unsafe { item.uniqueIdentifier() }.to_string();
                    if let Some(date) = SystemIndexing::date_for_identifier(&identifier) {
                        found.insert(date);
                    }
                }
            });
            let (done, receiver) = completion();
            // SAFETY: objects created here, configured before `start`; the
            // blocks are retained by the query.
            let query = unsafe {
                let context = CSSearchQueryContext::init(CSSearchQueryContext::alloc());
                context.setFetchAttributes(&strings(&["title".to_owned()]));
                let query = CSSearchQuery::initWithQueryString_queryContext(
                    CSSearchQuery::alloc(),
                    &NSString::from_str(&query_string(trimmed)),
                    Some(&context),
                );
                query.setFoundItemsHandler(Some(&found_items));
                query.setCompletionHandler(Some(&done));
                query.start();
                query
            };
            (RunningQuery(query), receiver)
        };
        let outcome = finished(receiver, "search").await;
        drop(running);
        outcome?;
        // Newest first, one row per day.
        let dates = collected.lock().unwrap_or_else(|p| p.into_inner()).iter().rev().copied().collect();
        Ok(Some(dates))
    }
}

#[cfg(test)]
mod tests {
    use super::query_string;

    #[test]
    fn query_strings_keep_what_was_typed_literal() {
        assert_eq!(query_string("rain"), r#"(title == "*rain*"cd) || (contentDescription == "*rain*"cd)"#);
        assert_eq!(query_string(r#"say "hi"\"#), r#"(title == "*say \"hi\"\\*"cd) || (contentDescription == "*say \"hi\"\\*"cd)"#);
    }
}
