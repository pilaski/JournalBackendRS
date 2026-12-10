//! Backends that keep a local copy and sync it with a server.

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::{Result, SyncEvent};

/// A backend that keeps a copy of a remote journal and syncs it.
#[async_trait]
pub trait SyncingStore: Send + Sync {
    /// Sends what is waiting and fetches what changed.
    async fn sync(&self) -> Result<SyncReport>;
    /// Where sync stands.
    async fn sync_state(&self) -> SyncState;
    /// Clashes waiting for a decision.
    async fn conflicts(&self) -> Vec<SyncConflict>;
    /// What sync did lately, newest first.
    async fn recent_activity(&self) -> Vec<SyncEvent>;
    /// The files the local copy holds.
    async fn held_files(&self) -> Vec<HeldFile>;
    /// Settles the clash on `path`.
    async fn resolve(&self, path: &str, choice: ConflictChoice) -> Result<()>;
}

/// A backend that may be showing a local copy instead of the real thing.
#[async_trait]
pub trait OfflineAwareStore: Send + Sync {
    /// Whether it is serving from a copy right now.
    async fn is_serving_from_a_copy(&self) -> bool;
}

/// A syncing backend that sends changes on its own, in the background.
#[async_trait]
pub trait BackgroundSending: Send + Sync {
    /// Turns background sending on or off.
    async fn set_sends_in_the_background(&self, on: bool);
    /// Sends what is waiting now.
    async fn send_waiting(&self);
    /// Whether it is sending right now.
    async fn is_sending(&self) -> bool;
    /// The changes waiting to be sent or decided.
    async fn waiting_changes(&self) -> Vec<WaitingChange>;
}

/// A file the local copy holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldFile {
    /// Its journal path.
    pub path: String,
    /// Its size.
    pub byte_count: u64,
    /// When it changed on the server.
    pub modified: Option<DateTime<Utc>>,
    /// Whether the copy is whole.
    pub is_complete: bool,
}

/// A clash: the same file changed here and on the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncConflict {
    /// Its journal path.
    pub path: String,
    /// Our version, as text.
    pub mine: Option<String>,
    /// The server's version, as text.
    pub theirs: Option<String>,
    /// When it was noticed.
    pub noticed_at: DateTime<Utc>,
}

impl SyncConflict {
    /// Whether both sides are text, so they can be shown side by side.
    pub fn can_be_compared(&self) -> bool {
        self.mine.is_some() && self.theirs.is_some()
    }
}

/// How to settle a clash.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConflictChoice {
    /// Keep ours.
    Mine,
    /// Keep the server's.
    Theirs,
    /// Keep both, one after the other.
    Both,
    /// Delete the file here and on the server.
    DeleteEverywhere,
    /// Keep this merged text.
    Merged(String),
}

/// What one sync did, in numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Files copied from the server.
    pub fetched: usize,
    /// Files sent to it.
    pub sent: usize,
    /// Files deleted on it.
    pub deleted: usize,
    /// Copies dropped.
    pub pruned: usize,
    /// Clashes found.
    pub conflicted: usize,
}

impl SyncReport {
    /// Whether nothing happened.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Where sync stands, for a status line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncState {
    /// Whether the journal is being shown from the local copy.
    pub is_serving_from_a_copy: bool,
    /// When the last full sync finished.
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Files in the copy.
    pub copied_files: usize,
    /// Bytes in the copy.
    pub copied_bytes: u64,
    /// Writes waiting to be sent.
    pub waiting_files: usize,
    /// Bytes waiting to be sent.
    pub waiting_bytes: u64,
    /// Deletions waiting to be sent.
    pub waiting_deletions: usize,
    /// Clashes waiting for a decision.
    pub waiting_decisions: usize,
}

impl SyncState {
    /// Whether anything is waiting at all.
    pub fn has_anything_waiting(&self) -> bool {
        self.waiting_files > 0 || self.waiting_deletions > 0 || self.waiting_decisions > 0
    }

    /// Whether anything is waiting to be sent.
    pub fn has_anything_to_send(&self) -> bool {
        self.waiting_files > 0 || self.waiting_deletions > 0
    }
}

/// What kind of change is waiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WaitingKind {
    /// A write to send.
    Write,
    /// A deletion to send.
    Deletion,
    /// A clash to decide.
    Decision,
}

/// A change waiting to be sent or decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingChange {
    /// Its journal path.
    pub path: String,
    /// What is waiting.
    pub kind: WaitingKind,
    /// How many bytes, for a write.
    pub byte_count: Option<u64>,
    /// Since when.
    pub since: Option<DateTime<Utc>>,
}

impl WaitingChange {
    /// A stable identity: kind and path.
    pub fn id(&self) -> String {
        format!("{:?}|{}", self.kind, self.path).to_lowercase()
    }
}
