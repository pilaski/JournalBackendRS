//! End-to-end tests of the local-folder backend against a temporary folder.

use std::fs;
use std::time::Duration;

use futures::StreamExt;
use journal_store::backend::{JournalSettings, OpenResult};
use journal_store::{BackendChange, CalendarDate, JournalBackend, JournalStoreError, SaveIntent};
use journal_store_local_folder::LocalFolderBackend;

fn day() -> CalendarDate {
    CalendarDate::new(2026, 9, 9)
}

async fn opened(folder: &tempfile::TempDir) -> LocalFolderBackend {
    let backend = LocalFolderBackend::at_path(folder.path()).expect("backend");
    let opened: OpenResult = backend.open().await.expect("open");
    let _ = opened;
    backend
}

#[tokio::test]
async fn creates_reads_writes_and_deletes_a_day() {
    let folder = tempfile::tempdir().unwrap();
    let backend = opened(&folder).await;

    let created = backend.create(day(), "# Wednesday\n\nHello #tag\n").await.unwrap();
    assert!(folder.path().join("2026-09-09.md").exists());
    assert!(matches!(backend.create(day(), "again").await, Err(JournalStoreError::EntryAlreadyExists(_))));

    let read = backend.entry(&created.id).await.unwrap();
    assert_eq!(read.text, "# Wednesday\n\nHello #tag\n");
    let summaries = backend.summaries().await.unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].date, day());

    let revision = read.metadata.revision.clone();
    let written = backend.write("Changed", &created.id, revision.as_ref(), SaveIntent::Commit).await.unwrap();
    assert_eq!(fs::read_to_string(folder.path().join("2026-09-09.md")).unwrap(), "Changed");

    // A write quoting a stale revision is refused once the file changed elsewhere.
    std::thread::sleep(Duration::from_millis(20));
    fs::write(folder.path().join("2026-09-09.md"), "Changed elsewhere, and longer").unwrap();
    let stale = backend.write("Mine", &created.id, written.revision.as_ref(), SaveIntent::Commit).await;
    assert!(matches!(stale, Err(JournalStoreError::Conflict { .. })), "{stale:?}");

    backend.delete(&created.id).await.unwrap();
    assert!(backend.entry_on(day()).await.unwrap().is_none());
}

#[tokio::test]
async fn keeps_pages() {
    let folder = tempfile::tempdir().unwrap();
    let backend = opened(&folder).await;
    let pages = backend.as_page_store().expect("pages");

    let created = pages.create_page("Recipes.md", "# Recipes\n").await.unwrap();
    assert_eq!(created.page.name, "Recipes.md");
    let listed = pages.pages().await.unwrap();
    assert_eq!(listed.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Recipes.md"]);
    // Pages are not days.
    assert!(backend.summaries().await.unwrap().is_empty());

    let read = pages.page("Recipes.md").await.unwrap().expect("page");
    pages.write_page("# Recipes\n\nSoup", "Recipes.md", read.page.metadata.revision.as_ref()).await.unwrap();
    assert_eq!(pages.page("Recipes.md").await.unwrap().unwrap().text, "# Recipes\n\nSoup");
    pages.delete_page("Recipes.md").await.unwrap();
    assert!(pages.page("Recipes.md").await.unwrap().is_none());
}

#[tokio::test]
async fn stores_attachments_inside_the_journal_only() {
    let folder = tempfile::tempdir().unwrap();
    let backend = opened(&folder).await;
    let attachments = backend.as_attachment_store().expect("attachments");

    let stored = attachments.store(b"picture", "Photo.jpg", day()).await.unwrap();
    assert!(stored.markdown_path.starts_with("attachments/"), "{}", stored.markdown_path);
    assert_eq!(attachments.attachment(&stored.markdown_path).await.unwrap().as_deref(), Some(&b"picture"[..]));
    let listed = attachments.stored_attachments().await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].markdown_path, stored.markdown_path);

    // Paths leaving the journal are never followed.
    assert_eq!(attachments.attachment("../outside.jpg").await.unwrap(), None);
    assert!(attachments.remove_attachment("/etc/passwd").await.is_err());

    attachments.remove_attachment(&stored.markdown_path).await.unwrap();
    assert!(attachments.stored_attachments().await.unwrap().is_empty());
}

#[tokio::test]
async fn reads_and_writes_journal_settings() {
    let folder = tempfile::tempdir().unwrap();
    let backend = opened(&folder).await;
    let store = backend.as_journal_settings_store().expect("settings");

    assert!(store.journal_settings().await.is_none());
    let settings = JournalSettings { name: Some("Travel".to_owned()), ..JournalSettings::default() };
    store.write_journal_settings(&settings).await.unwrap();
    assert!(folder.path().join(JournalSettings::FILE_NAME).exists());
    assert_eq!(store.journal_settings().await.and_then(|s| s.name).as_deref(), Some("Travel"));
    store.remove_journal_settings().await.unwrap();
    assert!(store.journal_settings().await.is_none());
}

#[tokio::test]
async fn reports_changes_made_elsewhere_but_not_its_own() {
    let folder = tempfile::tempdir().unwrap();
    let backend = opened(&folder).await;
    let mut changes = backend.changes().await;

    // Its own write is not reported...
    backend.create(day(), "mine").await.unwrap();
    backend.look_for_changes();
    // ...but a file written by someone else is.
    fs::write(folder.path().join("2026-09-10.md"), "theirs").unwrap();
    backend.look_for_changes();
    let change = tokio::time::timeout(Duration::from_secs(1), changes.next()).await.unwrap().unwrap();
    assert_eq!(change, BackendChange::EntryChanged(journal_store::EntryId::new("2026-09-10")));

    fs::remove_file(folder.path().join("2026-09-10.md")).unwrap();
    backend.look_for_changes();
    let change = tokio::time::timeout(Duration::from_secs(1), changes.next()).await.unwrap().unwrap();
    assert_eq!(change, BackendChange::EntryRemoved(journal_store::EntryId::new("2026-09-10")));

    fs::write(folder.path().join("Someone's page.md"), "page").unwrap();
    backend.look_for_changes();
    let change = tokio::time::timeout(Duration::from_secs(1), changes.next()).await.unwrap().unwrap();
    assert_eq!(change, BackendChange::ListInvalidated);
    backend.close().await;
}

/// With file-system events, a change elsewhere is reported long before the
/// timer would look (here: an hour).
#[cfg(feature = "watch")]
#[tokio::test(flavor = "multi_thread")]
async fn file_system_events_wake_a_look() {
    use journal_store::backend::{AttachmentLocation, FlatDatedLayout, FolderReference};

    let folder = tempfile::tempdir().unwrap();
    let backend = LocalFolderBackend::with_options(
        FolderReference::from_path(folder.path()).unwrap(),
        AttachmentLocation::default(),
        FlatDatedLayout::default(),
        Duration::from_secs(3600),
    );
    backend.open().await.unwrap();
    let mut changes = backend.changes().await;
    // Let the watcher start before the change it should see.
    tokio::time::sleep(Duration::from_millis(200)).await;

    fs::write(folder.path().join("2026-09-10.md"), "theirs").unwrap();
    let change = tokio::time::timeout(Duration::from_secs(5), changes.next()).await.expect("reported by an event").unwrap();
    assert_eq!(change, BackendChange::EntryChanged(journal_store::EntryId::new("2026-09-10")));
    backend.close().await;
}

/// A platform's folder access is asked to resolve the folder, coordinates
/// every read and write, and its grant is released on close.
#[tokio::test]
async fn goes_through_the_platforms_folder_access() {
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use journal_store::backend::{AttachmentLocation, FolderReference};
    use journal_store_local_folder::{FileOperation, FolderAccess, ResolvedFolder};

    #[derive(Default)]
    struct Counting {
        reads: AtomicUsize,
        writes: AtomicUsize,
        grants: Arc<AtomicUsize>,
    }
    /// Counts the grants alive.
    struct Grant(Arc<AtomicUsize>);
    impl Drop for Grant {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    impl FolderAccess for Counting {
        fn resolve(&self, reference: &FolderReference) -> journal_store::Result<ResolvedFolder> {
            self.grants.fetch_add(1, Ordering::SeqCst);
            Ok(ResolvedFolder {
                path: reference.resolved_path().unwrap(),
                refreshed: None,
                access: Some(Box::new(Grant(self.grants.clone()))),
            })
        }
        fn coordinate_reading(&self, path: &Path, read: FileOperation<'_>) -> journal_store::Result<()> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            read(path)
        }
        fn coordinate_writing(&self, path: &Path, _deleting: bool, write: FileOperation<'_>) -> journal_store::Result<()> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            write(path)
        }
    }

    let folder = tempfile::tempdir().unwrap();
    let access = Arc::new(Counting::default());
    let backend = LocalFolderBackend::new(FolderReference::from_path(folder.path()).unwrap(), AttachmentLocation::default())
        .with_access(access.clone());
    backend.open().await.unwrap();
    assert_eq!(access.grants.load(Ordering::SeqCst), 1);

    let created = backend.create(day(), "Hello").await.unwrap();
    let writes = access.writes.load(Ordering::SeqCst);
    assert!(writes >= 1);
    assert_eq!(backend.entry(&created.id).await.unwrap().text, "Hello");
    assert!(access.reads.load(Ordering::SeqCst) >= 1);
    backend.delete(&created.id).await.unwrap();
    assert!(access.writes.load(Ordering::SeqCst) > writes);

    backend.close().await;
    assert_eq!(access.grants.load(Ordering::SeqCst), 0, "the grant is released on close");
}
