//! End-to-end tests of the WebDAV backend against an in-memory server.

mod mock_server;

use std::sync::Arc;

use journal_store::backend::{ConflictChoice, SecretRef, WaitingKind};
use journal_store::configuration::{InMemorySecretStore, SecretStore};
use journal_store::{CalendarDate, EntryId, JournalBackend, JournalStoreError, SaveIntent};
use journal_store_webdav::{WebDavBackend, WebDavOptions};
use mock_server::MockServer;

const DAY: &str = "/dav/Journal/2026-09-09.md";

fn day() -> CalendarDate {
    CalendarDate::new(2026, 9, 9)
}

fn backend(server: &MockServer, local: Option<&std::path::Path>) -> WebDavBackend {
    let secrets = Arc::new(InMemorySecretStore::default());
    let password = SecretRef::new("pw");
    secrets.set_secret(Some("secret"), &password).unwrap();
    let mut options = WebDavOptions::new(format!("{}/dav/Journal", server.address).parse().unwrap(), "me", password);
    options.allows_insecure_transport = true;
    options.local_directory = local.map(|p| p.to_path_buf());
    WebDavBackend::new(options, secrets)
}

#[tokio::test]
async fn refuses_plain_http_unless_allowed() {
    let server = MockServer::start().await;
    let secrets = Arc::new(InMemorySecretStore::default());
    let options = WebDavOptions::new(format!("{}/dav/Journal", server.address).parse().unwrap(), "me", SecretRef::new("pw"));
    let backend = WebDavBackend::new(options, secrets);
    assert!(matches!(backend.open().await, Err(JournalStoreError::InvalidConfiguration { .. })));
}

#[tokio::test]
async fn creates_lists_reads_writes_and_deletes() {
    let server = MockServer::start().await;
    let backend = backend(&server, None);
    backend.open().await.unwrap();
    assert!(server.store.lock().unwrap().folders.contains("/dav/Journal"));

    let created = backend.create(day(), "# Hello\n").await.unwrap();
    assert_eq!(server.store.lock().unwrap().text(DAY).as_deref(), Some("# Hello\n"));
    assert!(matches!(backend.create(day(), "again").await, Err(JournalStoreError::EntryAlreadyExists(_))));

    let summaries = backend.summaries().await.unwrap();
    assert_eq!(summaries.len(), 1);
    let read = backend.entry(&created.id).await.unwrap();
    assert_eq!(read.text, "# Hello\n");

    backend.write("# Changed\n", &created.id, read.metadata.revision.as_ref(), SaveIntent::Commit).await.unwrap();
    assert_eq!(server.store.lock().unwrap().text(DAY).as_deref(), Some("# Changed\n"));

    backend.delete(&created.id).await.unwrap();
    assert!(server.store.lock().unwrap().text(DAY).is_none());
}

#[tokio::test]
async fn a_stale_write_is_kept_as_a_clash_for_the_user() {
    let server = MockServer::start().await;
    let local = tempfile::tempdir().unwrap();
    let backend = backend(&server, Some(local.path()));
    backend.open().await.unwrap();
    let created = backend.create(day(), "Mine before\n").await.unwrap();
    let quoted = backend.entry(&created.id).await.unwrap().metadata.revision;

    // Another device changes the day.
    server.store.lock().unwrap().put(DAY, b"Theirs\n");

    let result = backend.write("Mine after\n", &created.id, quoted.as_ref(), SaveIntent::Commit).await;
    assert!(matches!(result, Err(JournalStoreError::Conflict { .. })), "{result:?}");
    let syncing = backend.as_syncing_store().unwrap();
    let conflicts = syncing.conflicts().await;
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0].theirs.as_deref(), Some("Theirs\n"));
    assert_eq!(conflicts[0].mine.as_deref(), Some("Mine after\n"));

    syncing.resolve(&conflicts[0].path, ConflictChoice::Mine).await.unwrap();
    assert!(syncing.conflicts().await.is_empty());
    assert_eq!(server.store.lock().unwrap().text(DAY).as_deref(), Some("Mine after\n"));
}

#[tokio::test]
async fn holds_writes_while_the_server_is_away_and_sends_them_on_sync() {
    let server = MockServer::start().await;
    let local = tempfile::tempdir().unwrap();
    let first = backend(&server, Some(local.path()));
    first.open().await.unwrap();
    first.create(day(), "Online\n").await.unwrap();
    first.as_syncing_store().unwrap().sync().await.unwrap();

    // The server goes away; a write is held, and survives a new backend.
    server.stop();
    let id = EntryId::new("2026-09-09");
    let quoted = first.entry(&id).await.unwrap().metadata.revision;
    first.write("Offline\n", &id, quoted.as_ref(), SaveIntent::Commit).await.unwrap();
    drop(first);

    let second = backend(&server, Some(local.path()));
    second.open().await.unwrap();
    assert_eq!(second.entry(&id).await.unwrap().text, "Offline\n");
    let waiting = second.as_background_sending().unwrap().waiting_changes().await;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].kind, WaitingKind::Write);
    let syncing = second.as_syncing_store().unwrap();
    assert!(syncing.sync().await.is_err(), "the server is still away");

    // It comes back: the next sync sends the held write.
    let mut server = server;
    server.restart().await;
    // (Reconnecting already sends what waits, before sync counts sends.)
    syncing.sync().await.unwrap();
    assert_eq!(server.store.lock().unwrap().text(DAY).as_deref(), Some("Offline\n"));
    assert!(second.as_background_sending().unwrap().waiting_changes().await.is_empty());
}

#[tokio::test]
async fn sync_fetches_new_files_and_prunes_gone_ones() {
    let server = MockServer::start().await;
    let local = tempfile::tempdir().unwrap();
    let backend = backend(&server, Some(local.path()));
    backend.open().await.unwrap();
    server.store.lock().unwrap().put("/dav/Journal/2026-09-10.md", b"From elsewhere\n");
    server.store.lock().unwrap().put("/dav/Journal/Recipes.md", b"# Recipes\n");

    let syncing = backend.as_syncing_store().unwrap();
    let report = syncing.sync().await.unwrap();
    assert_eq!(report.fetched, 2);
    let held = syncing.held_files().await;
    assert_eq!(held.len(), 2, "{held:?}");

    server.store.lock().unwrap().files.remove("/dav/Journal/Recipes.md");
    let report = syncing.sync().await.unwrap();
    assert_eq!(report.pruned, 1);
    let pages = backend.as_page_store().unwrap().pages().await.unwrap();
    assert!(pages.is_empty());
}

#[tokio::test]
async fn stores_attachments_in_the_resources_folder() {
    let server = MockServer::start().await;
    let backend = backend(&server, None);
    backend.open().await.unwrap();
    let attachments = backend.as_attachment_store().unwrap();
    let stored = attachments.store(b"jpeg", "Photo.jpg", day()).await.unwrap();
    assert!(stored.markdown_path.starts_with("attachments/"));
    assert_eq!(attachments.attachment(&stored.markdown_path).await.unwrap().as_deref(), Some(&b"jpeg"[..]));
    let listed = attachments.stored_attachments().await.unwrap();
    assert_eq!(listed.len(), 1);
    attachments.remove_attachment(&stored.markdown_path).await.unwrap();
    assert!(attachments.stored_attachments().await.unwrap().is_empty());
}
