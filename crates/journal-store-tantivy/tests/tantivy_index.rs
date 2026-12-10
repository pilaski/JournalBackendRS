//! The full-text index's behaviour, through the core's `EntryIndex` trait.

use journal_store::search::{EntryIndex, IndexPayload, SystemIndexing};
use journal_store::CalendarDate;
use journal_store_tantivy::TantivyEntryIndex;

fn date(day: u32) -> CalendarDate {
    CalendarDate::new(2026, 9, day)
}

/// An entry as the library hands it over under full-text indexing.
fn entry(day: u32, title: &str, body: &str, tags: &[&str]) -> IndexPayload {
    IndexPayload {
        identifier: SystemIndexing::identifier(date(day)),
        domain: SystemIndexing::DOMAIN.to_owned(),
        title: title.to_owned(),
        body: Some(body.to_owned()),
        keywords: tags.iter().map(|t| (*t).to_owned()).collect(),
        date: None,
    }
}

async fn found(index: &TantivyEntryIndex, text: &str) -> Vec<CalendarDate> {
    index.search(text).await.unwrap().expect("the index can search")
}

async fn sample() -> TantivyEntryIndex {
    let index = TantivyEntryIndex::in_memory().unwrap();
    index
        .index(vec![
            entry(1, "2026-09-01 — Hiking", "Walking up the hill with Anna.", &["outdoors"]),
            entry(2, "2026-09-02", "Coffee at the Café Central.", &[]),
            entry(3, "2026-09-03 — Reading", "A quiet day, reading at home.", &["books"]),
        ])
        .await
        .unwrap();
    index
}

#[tokio::test]
async fn finds_words_in_titles_texts_and_tags_newest_first() {
    let index = sample().await;
    assert_eq!(found(&index, "hiking").await, vec![date(1)]);
    assert_eq!(found(&index, "anna").await, vec![date(1)]);
    assert_eq!(found(&index, "books").await, vec![date(3)]);
    assert_eq!(found(&index, "the").await, vec![date(2), date(1)]);
}

#[tokio::test]
async fn matches_word_beginnings_and_folds_case_and_accents() {
    let index = sample().await;
    assert_eq!(found(&index, "walk").await, vec![date(1)]);
    assert_eq!(found(&index, "CAFE").await, vec![date(2)]);
    assert_eq!(found(&index, "café").await, vec![date(2)]);
    // Only the start of a word: "alking" is inside "walking".
    assert!(found(&index, "alking").await.is_empty());
}

#[tokio::test]
async fn every_word_must_match() {
    let index = sample().await;
    assert_eq!(found(&index, "reading home").await, vec![date(3)]);
    assert!(found(&index, "reading hill").await.is_empty());
}

#[tokio::test]
async fn text_with_no_words_is_left_to_the_library() {
    let index = sample().await;
    assert_eq!(index.search("—!?").await.unwrap(), None);
}

#[tokio::test]
async fn replaces_and_removes_entries() {
    let index = sample().await;
    index.index(vec![entry(1, "2026-09-01", "Rain all day.", &[])]).await.unwrap();
    assert!(found(&index, "hiking").await.is_empty());
    assert_eq!(found(&index, "rain").await, vec![date(1)]);

    index.remove(vec![SystemIndexing::identifier(date(1))]).await.unwrap();
    assert!(found(&index, "rain").await.is_empty());

    index.remove_all().await.unwrap();
    assert!(found(&index, "coffee").await.is_empty());
}

#[tokio::test]
async fn titles_only_payloads_do_not_find_the_text() {
    let index = TantivyEntryIndex::in_memory().unwrap();
    let summary_only = IndexPayload { body: None, keywords: Vec::new(), ..entry(4, "2026-09-04 — Secret plans", "Hidden words.", &["private"]) };
    index.index(vec![summary_only]).await.unwrap();
    assert_eq!(found(&index, "plans").await, vec![date(4)]);
    assert!(found(&index, "hidden").await.is_empty());
    assert!(found(&index, "private").await.is_empty());
}

#[tokio::test]
async fn an_index_on_disk_survives_reopening() {
    let folder = tempfile::tempdir().unwrap();
    {
        let index = TantivyEntryIndex::open(folder.path().join("SearchIndex")).unwrap();
        index.index(vec![entry(5, "2026-09-05", "Remembered after a restart.", &[])]).await.unwrap();
    }
    let index = TantivyEntryIndex::open(folder.path().join("SearchIndex")).unwrap();
    assert_eq!(found(&index, "remembered").await, vec![date(5)]);
}
