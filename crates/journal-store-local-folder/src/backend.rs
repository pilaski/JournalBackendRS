//! The backend itself: opening the folder, listing, reading and writing days.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use journal_store::backend::{
    AttachmentLocation, AttachmentStore, BackendCapabilities, BackendChange, BackendSettings, EntryLayout,
    FlatDatedLayout, FolderReference, ForeignFileStore, JournalArrangement, JournalSettingsStore, OpenResult, PageStore,
    RepositoryStore, SaveIntent, SettingValue,
};
use journal_store::{
    CalendarDate, EntryDigest, EntryDigestCache, EntryId, EntryMetadata, EntryRevision, EntrySummary, JournalBackend,
    JournalEntry, JournalStoreError, Result,
};

use crate::access::{FolderAccess, PlainFolderAccess};
use crate::LocalFolderKind;

/// A journal in a folder on this device.
///
/// Cheap to clone: clones share one folder, one watcher and one state.
///
/// File I/O is done inline (not on a blocking pool): journal files are small
/// and local, which is the same trade the Swift actor makes.
#[derive(Clone)]
pub struct LocalFolderBackend {
    pub(crate) inner: Arc<Inner>,
}

/// What every clone shares.
pub(crate) struct Inner {
    /// The folder as configured.
    pub reference: FolderReference,
    /// How days map onto file names.
    pub layout: FlatDatedLayout,
    /// What this backend can do, as declared.
    pub capabilities: BackendCapabilities,
    /// How often the folder is looked at for changes made elsewhere.
    pub look_interval: Duration,
    /// How the folder and its files are got at (bookmarks, coordination).
    pub access: Arc<dyn FolderAccess>,
    /// Everything that changes while open.
    pub state: Mutex<State>,
}

/// Mutable state, behind a lock that is never held across an `.await`.
pub(crate) struct State {
    /// The open folder, or `None` before `open` and after `close`.
    pub folder: Option<PathBuf>,
    /// Where resources go, and where days and pages are.
    pub attachments: AttachmentLocation,
    /// The revision of each watched file at the last look.
    pub watched_revisions: HashMap<String, String>,
    /// Where change notifications go, while someone listens.
    pub changes: Option<tokio::sync::mpsc::UnboundedSender<BackendChange>>,
    /// The task looking at the folder.
    pub looking: Option<tokio::task::JoinHandle<()>>,
    /// What keeps the folder usable while open (see [`ResolvedFolder::access`]).
    ///
    /// [`ResolvedFolder::access`]: crate::ResolvedFolder::access
    pub access_grant: Option<Box<dyn std::any::Any + Send + Sync>>,
}

impl LocalFolderBackend {
    /// How often the folder is looked at for changes, by default, when no
    /// file-system events can be had (the `watch` feature is off, or the
    /// platform refuses to watch this folder). With events, a look follows
    /// each change and the timer only runs once a minute as a safety net.
    /// The Swift version does the same: events on Apple platforms, this same
    /// five-second look everywhere else.
    pub const DEFAULT_LOOK_INTERVAL: Duration = Duration::from_secs(5);

    /// A backend for `folder`, keeping resources as `attachments` says.
    pub fn new(folder: FolderReference, attachments: AttachmentLocation) -> Self {
        Self::with_options(folder, attachments, FlatDatedLayout::default(), Self::DEFAULT_LOOK_INTERVAL)
    }

    /// A backend with every option spelled out.
    pub fn with_options(
        folder: FolderReference,
        attachments: AttachmentLocation,
        layout: FlatDatedLayout,
        look_interval: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                reference: folder,
                layout,
                capabilities: BackendCapabilities {
                    is_read_only: false,
                    supports_deletion: true,
                    emits_change_notifications: true,
                    detects_conflicts: true,
                    needs_network: false,
                    has_publish_step: false,
                    stores_attachments: true,
                    searches_remotely: false,
                },
                look_interval,
                access: Arc::new(PlainFolderAccess),
                state: Mutex::new(State {
                    folder: None,
                    attachments,
                    watched_revisions: HashMap::new(),
                    changes: None,
                    looking: None,
                    access_grant: None,
                }),
            }),
        }
    }

    /// The same backend, getting at its folder through `access` (on Apple
    /// platforms: bookmarks, file coordination, iCloud downloads). Call
    /// before opening.
    pub fn with_access(self, access: Arc<dyn FolderAccess>) -> Self {
        let inner = match Arc::try_unwrap(self.inner) {
            Ok(inner) => inner,
            Err(shared) => panic!("with_access is for a backend not yet shared ({} clones)", Arc::strong_count(&shared)),
        };
        Self { inner: Arc::new(Inner { access, ..inner }) }
    }

    /// A backend for the folder at `path`, with default settings.
    pub fn at_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::new(FolderReference::from_path(path)?, AttachmentLocation::default()))
    }
}

impl Inner {
    /// The state, locked.
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("local folder state lock")
    }

    /// The open folder, or `NotOpen`.
    pub fn require_folder(&self) -> Result<PathBuf> {
        self.state().folder.clone().ok_or(JournalStoreError::NotOpen)
    }

    /// Where days and pages are.
    pub fn arrangement(&self) -> JournalArrangement {
        self.state().attachments.arrangement.clone()
    }

    /// Where resources go.
    pub fn attachments(&self) -> AttachmentLocation {
        self.state().attachments.clone()
    }

    /// A folder inside the journal.
    pub fn directory(&self, components: &[String]) -> Result<PathBuf> {
        Ok(components.iter().fold(self.require_folder()?, |p, c| p.join(c)))
    }

    /// The folder days are kept in.
    pub fn days_directory(&self) -> Result<PathBuf> {
        self.directory(&self.arrangement().days_folder)
    }

    /// The file of the day `date`.
    pub fn path_for(&self, date: CalendarDate) -> Result<PathBuf> {
        Ok(self.layout.relative_path(date).iter().fold(self.days_directory()?, |p, c| p.join(c)))
    }

    /// What the file system says about a file. The revision is modification
    /// time (seconds since 1970) and size, as the Swift version spells it.
    pub fn metadata_at(path: &Path) -> EntryMetadata {
        let Ok(meta) = fs::metadata(path) else { return EntryMetadata::default() };
        let modified_at: Option<DateTime<Utc>> = meta.modified().ok().map(DateTime::<Utc>::from);
        let byte_count = meta.len();
        let revision = modified_at.map(|m| {
            let seconds = m.timestamp() as f64 + f64::from(m.timestamp_subsec_nanos()) / 1e9;
            EntryRevision::new(format!("{seconds}-{byte_count}"))
        });
        EntryMetadata { revision, modified_at, byte_count: Some(byte_count), ..Default::default() }
    }

    /// Writes `data` to `path` as [`write_atomically`](Self::write_atomically)
    /// does, coordinated with other processes.
    pub fn coordinated_write(&self, data: &[u8], path: &Path) -> Result<()> {
        self.access.coordinate_writing(path, false, &mut |target| Self::write_atomically(data, target))
    }

    /// Removes `path` (if it is there), coordinated with other processes.
    pub fn coordinated_remove(&self, path: &Path) -> Result<()> {
        self.access.coordinate_writing(path, true, &mut |target| match fs::remove_file(target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(JournalStoreError::storage(error.to_string())),
        })
    }

    /// Reads `path`, coordinated with other processes. Errors keep their
    /// `io` kind, so a caller can tell a missing file apart.
    pub fn coordinated_read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        let mut outcome = None;
        let coordinated = self.access.coordinate_reading(path, &mut |target| {
            outcome = Some(fs::read(target));
            Ok(())
        });
        match (coordinated, outcome) {
            (Ok(()), Some(read)) => read,
            (Err(error), _) => Err(std::io::Error::other(error.to_string())),
            (Ok(()), None) => Err(std::io::Error::other("The file was not read.")),
        }
    }

    /// Writes `data` to `path` through a scratch file and a rename, creating
    /// the folder if needed.
    pub fn write_atomically(data: &[u8], path: &Path) -> Result<()> {
        let directory = path.parent().ok_or_else(|| JournalStoreError::storage("A file needs a folder."))?;
        fs::create_dir_all(directory).map_err(|e| JournalStoreError::storage(e.to_string()))?;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let scratch = directory.join(format!(".{name}.{}.writing", std::process::id()));
        fs::write(&scratch, data)
            .and_then(|_| fs::rename(&scratch, path))
            .map_err(|e| {
                let _ = fs::remove_file(&scratch);
                JournalStoreError::storage(e.to_string())
            })
    }

    /// The day an entry id names, or `EntryNotFound`.
    pub fn date_for(&self, id: &EntryId) -> Result<CalendarDate> {
        self.layout.date_for_entry_id(id).ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))
    }

    /// Whether `path` is a folder.
    pub fn is_folder(path: &Path) -> bool {
        fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
    }

    /// The names in a folder.
    pub fn names_in(path: &Path) -> std::io::Result<Vec<String>> {
        Ok(fs::read_dir(path)?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
    }

    /// A newly created journal (resources folder `resources`) that already
    /// has an `attachments` folder and no `resources` folder keeps using the
    /// older one, rather than starting a second.
    fn keeping_an_older_resources_folder(&self, root: &Path) -> Option<AttachmentLocation> {
        let attachments = self.attachments();
        if attachments.subfolder != AttachmentLocation::NEW_JOURNAL_SUBFOLDER {
            return None;
        }
        if Self::is_folder(&root.join(AttachmentLocation::NEW_JOURNAL_SUBFOLDER))
            || !Self::is_folder(&root.join(AttachmentLocation::DEFAULT_SUBFOLDER))
        {
            return None;
        }
        Some(attachments.with_subfolder(AttachmentLocation::DEFAULT_SUBFOLDER))
    }

    /// One listed file: its name, metadata if the listing knew it, and
    /// whether it is an iCloud placeholder (not downloaded yet).
    pub fn listed_files(root: &Path) -> std::io::Result<Vec<(String, bool)>> {
        let names = Self::names_in(root)?;
        let present: std::collections::HashSet<&String> = names.iter().collect();
        Ok(names
            .iter()
            .filter_map(|name| match crate::coordination::name_behind_placeholder(name) {
                Some(real) if present.contains(&real) => None,
                Some(real) => Some((real, true)),
                None => Some((name.clone(), false)),
            })
            .collect())
    }
}

#[async_trait]
impl JournalBackend for LocalFolderBackend {
    fn capabilities(&self) -> BackendCapabilities {
        self.inner.capabilities
    }

    async fn open(&self) -> Result<OpenResult> {
        let inner = &self.inner;
        let mut result = OpenResult::default();
        let resolved = inner.access.resolve(&inner.reference)?;
        let path = resolved.path;
        if let Some(refreshed) = resolved.refreshed {
            let mut settings = BackendSettings::default();
            settings.set(LocalFolderKind::FOLDER_KEY, Some(SettingValue::Folder(refreshed)));
            result.updated_settings = Some(settings);
        }
        inner.state().access_grant = resolved.access;
        // A folder kept by path inside an earlier app container is the same
        // folder in this one (an iOS restore); hand the corrected path back.
        let path = match std::env::var_os("HOME").map(PathBuf::from).and_then(|home| {
            FolderReference::relocated_into_container(&inner.reference.url, &home)
        }) {
            Some(moved) if inner.reference.bookmark.is_none() => {
                let mut settings = BackendSettings::default();
                settings.set(
                    LocalFolderKind::FOLDER_KEY,
                    Some(SettingValue::Folder(FolderReference {
                        url: moved.clone(),
                        bookmark: None,
                        subpath: inner.reference.subpath.clone(),
                    })),
                );
                result.updated_settings = Some(settings);
                moved.to_file_path().unwrap_or(path)
            }
            _ => path,
        };
        match fs::metadata(&path) {
            Ok(meta) if !meta.is_dir() => {
                return Err(JournalStoreError::LocationUnavailable {
                    reason: format!("{} is a file, not a folder.", path.file_name().unwrap_or_default().to_string_lossy()),
                })
            }
            Ok(_) => {}
            Err(_) => fs::create_dir_all(&path).map_err(|e| JournalStoreError::LocationUnavailable {
                reason: format!("It could not be created. {e}"),
            })?,
        }
        inner.state().folder = Some(path.clone());
        let arrangement = inner.arrangement();
        if !arrangement.is_top_level() {
            let _ = fs::create_dir_all(inner.days_directory()?);
        }
        if let Some(kept) = inner.keeping_an_older_resources_folder(&path) {
            let subfolder = kept.subfolder.clone();
            inner.state().attachments = kept;
            let mut settings = result.updated_settings.take().unwrap_or_default();
            settings.set(LocalFolderKind::ATTACHMENT_FOLDER_KEY, Some(SettingValue::Text(subfolder)));
            result.updated_settings = Some(settings);
        }
        let writable = fs::metadata(&path).map(|m| !m.permissions().readonly()).unwrap_or(false);
        if !writable {
            let mut narrowed = inner.capabilities;
            narrowed.is_read_only = true;
            narrowed.supports_deletion = false;
            narrowed.stores_attachments = false;
            result.capabilities = Some(narrowed);
        }
        Ok(result)
    }

    async fn close(&self) {
        self.stop_watching();
        let mut state = self.inner.state();
        state.folder = None;
        // Ends the platform's access to the folder, if it granted any.
        state.access_grant = None;
    }

    async fn summaries(&self) -> Result<Vec<EntrySummary>> {
        self.summaries_reusing(&EntryDigestCache::default()).await
    }

    async fn summaries_reusing(&self, known: &EntryDigestCache) -> Result<Vec<EntrySummary>> {
        let inner = &self.inner;
        if inner.arrangement().is_pages_collection {
            return Ok(Vec::new());
        }
        let root = inner.days_directory()?;
        let files = Inner::listed_files(&root).map_err(|e| JournalStoreError::LocationUnavailable { reason: e.to_string() })?;
        let mut results = Vec::with_capacity(files.len());
        for (name, is_placeholder) in files {
            let Some(date) = inner.layout.date_for_name(&name) else { continue };
            let path = root.join(&name);
            let id = inner.layout.entry_id(date);
            if is_placeholder {
                // Not downloaded yet: show what is known, read it later.
                let summary = EntrySummary::new(id.clone(), date);
                results.push(known.get(&id).map_or(summary.clone(), |d| d.applied(&summary)));
                continue;
            }
            let metadata = Inner::metadata_at(&path);
            let digest = match known.get(&id) {
                Some(kept) if metadata.revision.is_some() && kept.is_current(metadata.revision.as_ref()) => kept.clone(),
                _ => {
                    let text = fs::read(&path).ok().and_then(|d| String::from_utf8(d).ok()).unwrap_or_default();
                    EntryDigest::from_text(&text, metadata.revision.clone())
                }
            };
            results.push(digest.applied(&EntrySummary::new(id, date).with_metadata(metadata)));
        }
        Ok(results)
    }

    async fn entry(&self, id: &EntryId) -> Result<JournalEntry> {
        let date = self.inner.date_for(id)?;
        self.entry_on(date).await?.ok_or_else(|| JournalStoreError::EntryNotFound(id.clone()))
    }

    async fn entry_on(&self, date: CalendarDate) -> Result<Option<JournalEntry>> {
        let path = self.inner.path_for(date)?;
        let Some(data) = self.read_document(&path).await? else { return Ok(None) };
        let id = self.inner.layout.entry_id(date);
        let text = String::from_utf8(data).map_err(|_| JournalStoreError::NotUtf8(id.clone()))?;
        Ok(Some(JournalEntry { id, date, text, metadata: Inner::metadata_at(&path) }))
    }

    async fn create(&self, date: CalendarDate, text: &str) -> Result<JournalEntry> {
        let path = self.inner.path_for(date)?;
        self.create_document(text.as_bytes(), &path, || JournalStoreError::EntryAlreadyExists(date))?;
        Ok(JournalEntry {
            id: self.inner.layout.entry_id(date),
            date,
            text: text.to_owned(),
            metadata: Inner::metadata_at(&path),
        })
    }

    async fn write(&self, text: &str, id: &EntryId, expecting: Option<&EntryRevision>, _intent: SaveIntent) -> Result<EntryMetadata> {
        let date = self.inner.date_for(id)?;
        let path = self.inner.path_for(date)?;
        self.write_document(text.as_bytes(), &path, expecting)
    }

    async fn delete(&self, id: &EntryId) -> Result<()> {
        let date = self.inner.date_for(id)?;
        let path = self.inner.path_for(date)?;
        if !crate::coordination::exists_or_is_coming(&path) {
            return Err(JournalStoreError::EntryNotFound(id.clone()));
        }
        self.delete_document(&path)
    }

    async fn changes(&self) -> BoxStream<'static, BackendChange> {
        self.start_changes()
    }

    fn as_journal_settings_store(&self) -> Option<&dyn JournalSettingsStore> {
        Some(self)
    }

    fn as_repository_store(&self) -> Option<&dyn RepositoryStore> {
        Some(self)
    }

    fn as_page_store(&self) -> Option<&dyn PageStore> {
        Some(self)
    }

    fn as_attachment_store(&self) -> Option<&dyn AttachmentStore> {
        Some(self)
    }

    fn as_foreign_file_store(&self) -> Option<&dyn ForeignFileStore> {
        Some(self)
    }
}
