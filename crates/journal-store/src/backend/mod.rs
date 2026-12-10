//! The backend abstraction: the trait, its optional abilities, the settings
//! a backend asks for, and the registry that makes one from a configuration.

mod arrangement;
mod attachment_location;
mod attachment_store;
mod capabilities;
mod descriptor;
mod error;
mod folder_listing;
mod foreign_files;
mod journal_backend;
pub mod journal_file;
pub mod journal_file_merge;
mod journal_settings;
mod layout;
pub mod local_store;
mod page_store;
mod registry;
mod repository_manifest;
mod settings;
mod syncing;

pub use arrangement::JournalArrangement;
pub use attachment_location::{AttachmentLocation, PagePlacement, Placement};
pub use attachment_store::{attachment_naming, AttachmentOwner, AttachmentReference, AttachmentStore, StoredAttachment};
pub use capabilities::BackendCapabilities;
pub use descriptor::{storage_provider_migration, BackendDescriptor, StorageProvider};
pub use error::{JournalStoreError, Recovery, Result};
pub use folder_listing::{ListedFolder, StorageFolderListing};
pub use foreign_files::{entry_adoption, ForeignFile, ForeignFileStore};
pub use journal_backend::{BackendChange, EntryQuery, JournalBackend, OpenResult, SaveIntent};
pub use journal_settings::{JournalSettings, JournalSettingsStore};
pub use layout::{EntryLayout, FlatDatedLayout};
pub use local_store::{
    ConflictOther, EditorDraft, EditorDrafts, HistoryReason, HistoryVersion, LocalMirror, MirrorRecord, NoteHistory,
    PendingConflicts, PendingDeletions, PendingWrites, SyncDirection, SyncEvent, SyncLog,
};
pub use page_store::{JournalPage, PageDocument, PageNaming, PageStore};
pub use registry::{BackendKindInfo, BackendRegistry, JournalBackendType};
pub use repository_manifest::{ManifestJournal, RepositoryManifest, RepositoryStore};
pub use settings::{
    upper_uuid, BackendKind, BackendSettings, BackendSettingsSchema, Field, FieldKind, FolderReference, SecretRef,
    SettingValue,
};
pub use syncing::{
    BackgroundSending, ConflictChoice, HeldFile, OfflineAwareStore, SyncConflict, SyncReport, SyncState, SyncingStore,
    WaitingChange, WaitingKind,
};
