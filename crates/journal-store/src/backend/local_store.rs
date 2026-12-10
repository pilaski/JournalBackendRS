//! Small on-device stores that back a syncing backend: the local mirror of a
//! remote journal, writes and deletions waiting to be sent, clashes waiting
//! for a decision, a log of what sync did, older versions of notes, and
//! unsaved editor drafts.
//!
//! Each store lives in a folder of its own under a parent directory the
//! caller chooses (the Swift version picked Application Support or Caches;
//! Rust has no single answer for that across platforms, so it is the
//! embedding app's call). Within that, each journal gets a folder named by
//! [`store_folder_name`], and each file a name from [`file_name_for_path`].
//!
//! Every write goes through a scratch file and a rename, so a crash never
//! leaves half a file behind.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::Result;
use crate::swift_json::reference_date;

/// A folder name for a journal's identity: readable, and unique by an FNV-1a
/// hash of the whole identity.
pub fn store_folder_name(identity: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in identity.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let readable: String = identity
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    format!("{readable}-{hash:x}")
}

/// A file name for a journal path: `%` and `/` escaped, reversibly.
pub fn file_name_for_path(path: &str) -> String {
    path.replace('%', "%25").replace('/', "%2F")
}

/// The journal path a file name stands for.
pub fn path_for_file_name(name: &str) -> String {
    name.replace("%2F", "/").replace("%25", "%")
}

/// Writes `data` to `target` through a scratch file beside it.
pub(crate) fn write_atomically(directory: &Path, target: &Path, data: &[u8]) -> Result<()> {
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let scratch = directory.join(format!(".{name}.writing"));
    {
        let mut file = fs::File::create(&scratch)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    fs::rename(&scratch, target)?;
    Ok(())
}

/// The names in a folder that are not hidden.
fn visible_names(directory: &Path) -> Vec<String> {
    fs::read_dir(directory)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

/// Makes `parent/<identity folder>` and returns it.
fn journal_directory(parent: &Path, identity: &str) -> Result<PathBuf> {
    let directory = parent.join(store_folder_name(identity));
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

// MARK: - Local mirror

/// What the mirror knows about one remote file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorRecord {
    /// The server's revision of the copy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// When the server says it changed.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "reference_date::option")]
    pub modified: Option<DateTime<Utc>>,
    /// Its size.
    pub byte_count: u64,
}

/// A copy of a remote journal on this device, so it can be read offline and
/// listed without the network.
///
/// The copy is files (one per journal path) and an index of what revision
/// each copy is. The index can also know a file the mirror has no copy of
/// (seen in a listing, never fetched).
#[derive(Clone, Debug)]
pub struct LocalMirror {
    /// The journal's mirror folder.
    pub directory: PathBuf,
}

impl LocalMirror {
    const INDEX_FILE: &'static str = "index.json";
    const STAMP_FILE: &'static str = "synced-at.json";

    /// The mirror for `identity`, under `parent/LocalMirror`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("LocalMirror"), identity)? })
    }

    /// The paths the mirror holds a copy of.
    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = visible_names(&self.directory)
            .into_iter()
            .filter(|n| n != Self::INDEX_FILE && n != Self::STAMP_FILE)
            .map(|n| path_for_file_name(&n))
            .collect();
        paths.sort();
        paths
    }

    /// The copy of `path`.
    pub fn data(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.url(path)).ok()
    }

    /// The copy of `path`, as text.
    pub fn text(&self, path: &str) -> Option<String> {
        self.data(path).and_then(|d| String::from_utf8(d).ok())
    }

    /// The bytes the index says the copies take.
    pub fn byte_count(&self) -> u64 {
        self.index().values().map(|r| r.byte_count).sum()
    }

    /// What the index says about `path`.
    pub fn record(&self, path: &str) -> Option<MirrorRecord> {
        self.index().remove(path)
    }

    /// Whether the mirror holds nothing.
    pub fn is_empty(&self) -> bool {
        self.paths().is_empty()
    }

    /// Keeps a copy of `path` at `revision`.
    pub fn store(&self, data: &[u8], path: &str, revision: Option<&str>, modified: Option<DateTime<Utc>>) -> Result<()> {
        write_atomically(&self.directory, &self.url(path), data)?;
        let mut records = self.index();
        records.insert(
            path.to_owned(),
            MirrorRecord { revision: revision.map(str::to_owned), modified, byte_count: data.len() as u64 },
        );
        self.write_index(&records)
    }

    /// Records a file seen in a listing, without a copy. Does nothing when a
    /// copy of another revision is held: the copy's record must keep saying
    /// which revision the copy is.
    pub fn note(&self, path: &str, revision: Option<&str>, modified: Option<DateTime<Utc>>, byte_count: Option<u64>) -> Result<()> {
        let mut records = self.index();
        let existing = records.get(path).cloned();
        if let Some(existing) = &existing {
            if existing.revision.as_deref() != revision && self.has_text(path) {
                return Ok(());
            }
        }
        records.insert(
            path.to_owned(),
            MirrorRecord {
                revision: revision.map(str::to_owned),
                modified,
                byte_count: byte_count.or(existing.map(|e| e.byte_count)).unwrap_or(0),
            },
        );
        self.write_index(&records)
    }

    /// Whether the copy of `path` is as long as the index says (a torn copy
    /// is not). True when there is no copy or no record.
    pub fn holds_what_it_records(&self, path: &str) -> bool {
        let Some(record) = self.record(path) else { return true };
        match fs::metadata(self.url(path)) {
            Ok(meta) => meta.len() == record.byte_count,
            Err(_) => true,
        }
    }

    /// Whether there is a copy of `path`.
    pub fn has_text(&self, path: &str) -> bool {
        self.url(path).exists()
    }

    /// Every path with a copy or a record.
    pub fn known_paths(&self) -> Vec<String> {
        let mut all: BTreeSet<String> = self.paths().into_iter().collect();
        all.extend(self.index().into_keys());
        all.into_iter().collect()
    }

    /// Forgets `path`: copy and record.
    pub fn remove(&self, path: &str) -> Result<()> {
        let target = self.url(path);
        if target.exists() {
            fs::remove_file(target)?;
        }
        let mut records = self.index();
        records.remove(path);
        self.write_index(&records)
    }

    /// Forgets every path `belongs` claims that is not in `wanted`.
    pub fn keep_only(&self, wanted: &BTreeSet<String>, belongs: impl Fn(&str) -> bool) -> Result<()> {
        for path in self.known_paths() {
            if belongs(&path) && !wanted.contains(&path) {
                self.remove(&path)?;
            }
        }
        Ok(())
    }

    /// Forgets everything.
    pub fn remove_all(&self) -> Result<()> {
        if self.directory.exists() {
            fs::remove_dir_all(&self.directory)?;
        }
        fs::create_dir_all(&self.directory)?;
        Ok(())
    }

    /// When the last full sync finished.
    pub fn last_synced_at(&self) -> Option<DateTime<Utc>> {
        let data = fs::read(self.directory.join(Self::STAMP_FILE)).ok()?;
        serde_json::from_slice::<f64>(&data).ok().map(reference_date::from_seconds)
    }

    /// Records that a full sync finished at `when`.
    pub fn record_sync(&self, when: DateTime<Utc>) -> Result<()> {
        let data = serde_json::to_vec(&reference_date::to_seconds(&when))?;
        write_atomically(&self.directory, &self.directory.join(Self::STAMP_FILE), &data)
    }

    fn index(&self) -> BTreeMap<String, MirrorRecord> {
        fs::read(self.directory.join(Self::INDEX_FILE))
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    fn write_index(&self, records: &BTreeMap<String, MirrorRecord>) -> Result<()> {
        write_atomically(&self.directory, &self.directory.join(Self::INDEX_FILE), &serde_json::to_vec(records)?)
    }

    fn url(&self, path: &str) -> PathBuf {
        self.directory.join(file_name_for_path(path))
    }
}

// MARK: - Pending writes

/// Writes made while the server could not be reached, held until they can
/// be sent. The newest text for a path replaces any older one.
#[derive(Clone, Debug)]
pub struct PendingWrites {
    /// The journal's folder of held writes.
    pub directory: PathBuf,
}

impl PendingWrites {
    /// The held writes for `identity`, under `parent/PendingWrites`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("PendingWrites"), identity)? })
    }

    /// The paths with a write waiting.
    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = visible_names(&self.directory).iter().map(|n| path_for_file_name(n)).collect();
        paths.sort();
        paths
    }

    /// The bytes waiting for `path`.
    pub fn data(&self, path: &str) -> Option<Vec<u8>> {
        fs::read(self.url(path)).ok()
    }

    /// The text waiting for `path`.
    pub fn text(&self, path: &str) -> Option<String> {
        self.data(path).and_then(|d| String::from_utf8(d).ok())
    }

    /// The bytes waiting in all.
    pub fn byte_count(&self) -> u64 {
        self.paths().iter().filter_map(|p| self.byte_count_for(p)).sum()
    }

    /// Whether nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.paths().is_empty()
    }

    /// When the write waiting for `path` was held.
    pub fn held_since(&self, path: &str) -> Option<DateTime<Utc>> {
        fs::metadata(self.url(path)).and_then(|m| m.modified()).ok().map(DateTime::<Utc>::from)
    }

    /// The size of the write waiting for `path`.
    pub fn byte_count_for(&self, path: &str) -> Option<u64> {
        fs::metadata(self.url(path)).ok().map(|m| m.len())
    }

    /// Holds `data` for `path`, replacing anything held before.
    pub fn hold(&self, data: &[u8], path: &str) -> Result<()> {
        write_atomically(&self.directory, &self.url(path), data)
    }

    /// Lets go of the write for `path` (it was sent, or superseded).
    pub fn release(&self, path: &str) -> Result<()> {
        let target = self.url(path);
        if target.exists() {
            fs::remove_file(target)?;
        }
        Ok(())
    }

    /// Lets go of everything.
    pub fn release_all(&self) -> Result<()> {
        for path in self.paths() {
            self.release(&path)?;
        }
        Ok(())
    }

    fn url(&self, path: &str) -> PathBuf {
        self.directory.join(file_name_for_path(path))
    }
}

// MARK: - Pending deletions

/// Deletions made while the server could not be reached.
#[derive(Clone, Debug)]
pub struct PendingDeletions {
    /// The journal's folder.
    pub directory: PathBuf,
}

impl PendingDeletions {
    const FILE: &'static str = "deletions.json";

    /// The queued deletions for `identity`, under `parent/PendingDeletions`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("PendingDeletions"), identity)? })
    }

    /// The paths waiting to be deleted, sorted.
    pub fn paths(&self) -> Vec<String> {
        self.stored().into_iter().collect()
    }

    /// Whether `path` is waiting to be deleted.
    pub fn contains(&self, path: &str) -> bool {
        self.stored().contains(path)
    }

    /// Whether nothing is waiting.
    pub fn is_empty(&self) -> bool {
        self.stored().is_empty()
    }

    /// Queues `path` for deletion.
    pub fn queue(&self, path: &str) -> Result<()> {
        let mut paths = self.stored();
        if paths.insert(path.to_owned()) {
            self.write(&paths)?;
        }
        Ok(())
    }

    /// Takes `path` off the queue.
    pub fn forget(&self, path: &str) -> Result<()> {
        let mut paths = self.stored();
        if paths.remove(path) {
            self.write(&paths)?;
        }
        Ok(())
    }

    /// Empties the queue.
    pub fn forget_all(&self) -> Result<()> {
        self.write(&BTreeSet::new())
    }

    /// Whether a queued path is safe to send a DELETE for: relative, with no
    /// empty, `.` or `..` component. A corrupted queue must not be able to
    /// delete the journal's folder or climb out of it.
    pub fn is_safe(path: &str) -> bool {
        !path.is_empty() && !path.starts_with('/') && path.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
    }

    fn stored(&self) -> BTreeSet<String> {
        fs::read(self.directory.join(Self::FILE))
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    fn write(&self, paths: &BTreeSet<String>) -> Result<()> {
        write_atomically(&self.directory, &self.directory.join(Self::FILE), &serde_json::to_vec(paths)?)
    }
}

// MARK: - Pending conflicts

/// The other side of a clash, kept until the user decides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictOther {
    /// The server's version.
    #[serde(with = "crate::swift_json::base64_data")]
    pub data: Vec<u8>,
    /// Its revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// When the clash was noticed.
    #[serde(with = "reference_date")]
    pub noticed_at: DateTime<Utc>,
}

impl ConflictOther {
    /// The server's version as text.
    pub fn text(&self) -> Option<String> {
        String::from_utf8(self.data.clone()).ok()
    }
}

/// Clashes waiting for a decision: for each path, the server's version.
/// (Ours is the pending write for the same path.)
#[derive(Clone, Debug)]
pub struct PendingConflicts {
    /// The journal's folder.
    pub directory: PathBuf,
}

impl PendingConflicts {
    /// The clashes for `identity`, under `parent/PendingConflicts`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("PendingConflicts"), identity)? })
    }

    /// The paths with a clash.
    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = visible_names(&self.directory).iter().map(|n| path_for_file_name(n)).collect();
        paths.sort();
        paths
    }

    /// The server's side of the clash on `path`.
    pub fn other(&self, path: &str) -> Option<ConflictOther> {
        fs::read(self.url(path)).ok().and_then(|d| serde_json::from_slice(&d).ok())
    }

    /// Whether `path` has a clash.
    pub fn contains(&self, path: &str) -> bool {
        self.url(path).exists()
    }

    /// Whether there are no clashes.
    pub fn is_empty(&self) -> bool {
        self.paths().is_empty()
    }

    /// Records a clash on `path`.
    pub fn record(&self, other: &ConflictOther, path: &str) -> Result<()> {
        write_atomically(&self.directory, &self.url(path), &serde_json::to_vec(other)?)
    }

    /// Forgets the clash on `path` (it was decided).
    pub fn resolve(&self, path: &str) -> Result<()> {
        let target = self.url(path);
        if target.exists() {
            fs::remove_file(target)?;
        }
        Ok(())
    }

    /// Forgets every clash.
    pub fn resolve_all(&self) -> Result<()> {
        for path in self.paths() {
            self.resolve(&path)?;
        }
        Ok(())
    }

    fn url(&self, path: &str) -> PathBuf {
        self.directory.join(file_name_for_path(path))
    }
}

// MARK: - Sync log

/// What sync did to a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncDirection {
    /// Copied from the server.
    Fetched,
    /// Sent to the server.
    Sent,
    /// Deleted on the server.
    Deleted,
    /// Dropped from the copy (gone from the server).
    Pruned,
    /// Found changed on both sides.
    Conflicted,
}

/// One thing sync did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncEvent {
    /// The journal path.
    pub path: String,
    /// What happened.
    pub direction: SyncDirection,
    /// When.
    #[serde(with = "reference_date")]
    pub at: DateTime<Utc>,
    /// How many bytes moved, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_count: Option<u64>,
}

impl SyncEvent {
    /// An event for `path`, now.
    pub fn new(path: impl Into<String>, direction: SyncDirection, byte_count: Option<u64>) -> Self {
        Self { path: path.into(), direction, at: Utc::now(), byte_count }
    }

    /// A stable identity: time, direction and path.
    pub fn id(&self) -> String {
        format!("{}\0{:?}\0{}", self.at.timestamp_millis(), self.direction, self.path)
    }
}

/// The last few hundred things sync did, newest first, for a "what
/// happened" screen.
#[derive(Clone, Debug)]
pub struct SyncLog {
    /// The journal's folder.
    pub directory: PathBuf,
}

impl SyncLog {
    /// The most events kept.
    pub const LIMIT: usize = 300;
    const FILE: &'static str = "events.json";

    /// The log for `identity`, under `parent/SyncLog`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("SyncLog"), identity)? })
    }

    /// Every kept event, newest first.
    pub fn events(&self) -> Vec<SyncEvent> {
        fs::read(self.directory.join(Self::FILE))
            .ok()
            .and_then(|d| serde_json::from_slice(&d).ok())
            .unwrap_or_default()
    }

    /// The events of the last pass: within a minute of the newest.
    pub fn last_pass(&self) -> Vec<SyncEvent> {
        let all = self.events();
        let Some(newest) = all.first().map(|e| e.at) else { return Vec::new() };
        all.into_iter().filter(|e| (newest - e.at).num_milliseconds() < 60_000).collect()
    }

    /// Whether nothing is logged.
    pub fn is_empty(&self) -> bool {
        self.events().is_empty()
    }

    /// Adds events, keeping the newest [`LIMIT`](Self::LIMIT).
    pub fn append(&self, events: &[SyncEvent]) -> Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let mut combined = events.to_vec();
        combined.sort_by_key(|e| std::cmp::Reverse(e.at));
        combined.extend(self.events());
        combined.truncate(Self::LIMIT);
        self.write(&combined)
    }

    /// Empties the log.
    pub fn clear(&self) -> Result<()> {
        self.write(&[])
    }

    fn write(&self, events: &[SyncEvent]) -> Result<()> {
        write_atomically(&self.directory, &self.directory.join(Self::FILE), &serde_json::to_vec(events)?)
    }
}

// MARK: - Note history

/// Why an older version of a note was kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HistoryReason {
    /// The user saved over it.
    Saved,
    /// Sync replaced it with the server's version.
    ReplacedBySync,
    /// A clash was settled.
    SettledAClash,
}

impl HistoryReason {
    /// The stored spelling.
    pub fn raw_value(&self) -> &'static str {
        match self {
            Self::Saved => "saved",
            Self::ReplacedBySync => "replacedBySync",
            Self::SettledAClash => "settledAClash",
        }
    }

    /// Reads the stored spelling.
    pub fn from_raw(raw: &str) -> Option<Self> {
        [Self::Saved, Self::ReplacedBySync, Self::SettledAClash].into_iter().find(|r| r.raw_value() == raw)
    }

    /// A label for people.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Saved => "Saved",
            Self::ReplacedBySync => "Before sync replaced it",
            Self::SettledAClash => "Before a clash was settled",
        }
    }
}

/// One kept version.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct HistoryVersion {
    /// Its file name.
    pub id: String,
    /// The note's journal path.
    pub path: String,
    /// When it was kept.
    pub saved_at: DateTime<Utc>,
    /// Its stored (compressed) size.
    pub character_count: u64,
    /// Why it was kept.
    pub reason: HistoryReason,
}

/// The last few versions of each note, so a save, a sync or a settled clash
/// can always be undone.
#[derive(Clone, Debug)]
pub struct NoteHistory {
    /// The journal's folder.
    pub directory: PathBuf,
}

impl NoteHistory {
    /// Versions kept per note.
    pub const KEEP: usize = 10;

    /// The history for `identity`, under `parent/NoteHistory`.
    pub fn new(identity: &str, parent: &Path) -> Result<Self> {
        Ok(Self { directory: journal_directory(&parent.join("NoteHistory"), identity)? })
    }

    /// Keeps `text` as a version of `path`, unless it is empty or the same as
    /// the newest kept version.
    pub fn record(&self, text: &str, path: &str, reason: HistoryReason, moment: DateTime<Utc>) {
        if text.is_empty() {
            return;
        }
        let folder = self.folder(path);
        let _ = fs::create_dir_all(&folder);
        if let Some(newest) = self.versions(path).first() {
            if self.text(newest).as_deref() == Some(text) {
                return;
            }
        }
        let name = format!("{}-{}.z", moment.timestamp_millis(), reason.raw_value());
        if let Some(packed) = compress(text.as_bytes()) {
            let _ = write_atomically(&folder, &folder.join(name), &packed);
        }
        self.prune(path);
    }

    fn prune(&self, path: &str) {
        for old in self.versions(path).iter().skip(Self::KEEP) {
            let _ = fs::remove_file(self.folder(path).join(&old.id));
        }
    }

    /// The kept versions of `path`, newest first.
    pub fn versions(&self, path: &str) -> Vec<HistoryVersion> {
        let folder = self.folder(path);
        let mut versions: Vec<HistoryVersion> = visible_names(&folder)
            .into_iter()
            .filter_map(|name| {
                let stem = name.strip_suffix(".z")?;
                let (millis, reason) = stem.split_once('-')?;
                let millis: f64 = millis.parse().ok()?;
                let reason = HistoryReason::from_raw(reason)?;
                let bytes = fs::metadata(folder.join(&name)).map(|m| m.len()).unwrap_or(0);
                Some(HistoryVersion {
                    saved_at: DateTime::<Utc>::from_timestamp_millis(millis as i64).unwrap_or_default(),
                    id: name,
                    path: path.to_owned(),
                    character_count: bytes,
                    reason,
                })
            })
            .collect();
        versions.sort_by_key(|v| std::cmp::Reverse(v.saved_at));
        versions
    }

    /// A kept version's text.
    pub fn text(&self, version: &HistoryVersion) -> Option<String> {
        let packed = fs::read(self.folder(&version.path).join(&version.id)).ok()?;
        String::from_utf8(decompress(&packed)).ok()
    }

    /// Every path with kept versions.
    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = fs::read_dir(&self.directory)
            .map(|e| e.filter_map(|e| e.ok()).map(|e| path_for_file_name(&e.file_name().to_string_lossy())).collect())
            .unwrap_or_default();
        paths.sort();
        paths
    }

    /// The bytes all kept versions take.
    pub fn byte_count(&self) -> u64 {
        fn walk(path: &Path) -> u64 {
            fs::read_dir(path)
                .map(|entries| {
                    entries
                        .filter_map(|e| e.ok())
                        .map(|e| match e.metadata() {
                            Ok(m) if m.is_dir() => walk(&e.path()),
                            Ok(m) => m.len(),
                            Err(_) => 0,
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        walk(&self.directory)
    }

    /// Forgets every kept version.
    pub fn remove_all(&self) -> Result<()> {
        if self.directory.exists() {
            fs::remove_dir_all(&self.directory)?;
        }
        fs::create_dir_all(&self.directory)?;
        Ok(())
    }

    fn folder(&self, path: &str) -> PathBuf {
        self.directory.join(file_name_for_path(path))
    }
}

/// Raw DEFLATE, the format Apple's `NSData.compressed(using: .zlib)` writes.
fn compress(data: &[u8]) -> Option<Vec<u8>> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(data).ok()?;
    encoder.finish().ok()
}

/// Inflates raw DEFLATE; returns the bytes unchanged if they are not
/// compressed (the Swift version stored them plain off Apple platforms).
fn decompress(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    match flate2::read::DeflateDecoder::new(data).read_to_end(&mut out) {
        Ok(_) => out,
        Err(_) => data.to_vec(),
    }
}

// MARK: - Editor drafts

/// Text typed into an editor and not yet saved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorDraft {
    /// The text.
    pub text: String,
    /// The title shown for it.
    pub title: String,
    /// When it was kept.
    #[serde(with = "reference_date")]
    pub saved_at: DateTime<Utc>,
}

/// Unsaved editor text, kept so a crash or a killed app loses nothing.
#[derive(Clone, Debug)]
pub struct EditorDrafts {
    /// The drafts folder.
    pub directory: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct StoredDraft {
    key: String,
    draft: EditorDraft,
}

impl EditorDrafts {
    /// The drafts under `parent/Drafts`.
    pub fn new(parent: &Path) -> Result<Self> {
        let directory = parent.join("Drafts");
        fs::create_dir_all(&directory)?;
        Ok(Self { directory })
    }

    /// The key for one document of one journal.
    pub fn key(journal: &uuid::Uuid, document: &str) -> String {
        format!("{}|{document}", journal.hyphenated().to_string().to_uppercase())
    }

    /// The draft kept under `key`.
    pub fn draft(&self, key: &str) -> Option<EditorDraft> {
        let stored: StoredDraft = serde_json::from_slice(&fs::read(self.url(key)).ok()?).ok()?;
        (stored.key == key).then_some(stored.draft)
    }

    /// Every draft, newest first.
    pub fn all(&self) -> Vec<(String, EditorDraft)> {
        let mut drafts: Vec<(String, EditorDraft)> = visible_names(&self.directory)
            .into_iter()
            .filter(|n| n.ends_with(".json"))
            .filter_map(|n| {
                let stored: StoredDraft = serde_json::from_slice(&fs::read(self.directory.join(n)).ok()?).ok()?;
                Some((stored.key, stored.draft))
            })
            .collect();
        drafts.sort_by_key(|d| std::cmp::Reverse(d.1.saved_at));
        drafts
    }

    /// Keeps `draft` under `key`.
    pub fn save(&self, draft: &EditorDraft, key: &str) {
        let stored = StoredDraft { key: key.to_owned(), draft: draft.clone() };
        if let Ok(data) = serde_json::to_vec(&stored) {
            let _ = write_atomically(&self.directory, &self.url(key), &data);
        }
    }

    /// Forgets the draft under `key`.
    pub fn remove(&self, key: &str) {
        let _ = fs::remove_file(self.url(key));
    }

    fn url(&self, key: &str) -> PathBuf {
        self.directory.join(format!("{}.json", store_folder_name(key)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_are_stable() {
        assert_eq!(store_folder_name(""), "-cbf29ce484222325");
        assert!(store_folder_name("https://x/y").starts_with("https---x-y-"));
        assert_eq!(path_for_file_name(&file_name_for_path("a/b%c")), "a/b%c");
    }

    #[test]
    fn mirror_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mirror = LocalMirror::new("j", dir.path()).unwrap();
        mirror.store(b"hello", "Days/a.md", Some("r1"), None).unwrap();
        assert_eq!(mirror.text("Days/a.md").as_deref(), Some("hello"));
        assert_eq!(mirror.record("Days/a.md").unwrap().revision.as_deref(), Some("r1"));
        mirror.note("Days/a.md", Some("r2"), None, Some(9)).unwrap();
        assert_eq!(mirror.record("Days/a.md").unwrap().revision.as_deref(), Some("r1"), "a held copy keeps its revision");
        mirror.note("b.md", Some("r3"), None, Some(4)).unwrap();
        assert_eq!(mirror.known_paths(), vec!["Days/a.md", "b.md"]);
        assert_eq!(mirror.paths(), vec!["Days/a.md"]);
        mirror.record_sync(Utc::now()).unwrap();
        assert!(mirror.last_synced_at().is_some());
    }

    #[test]
    fn pending_and_history() {
        let dir = tempfile::tempdir().unwrap();
        let deletions = PendingDeletions::new("j", dir.path()).unwrap();
        deletions.queue("a.md").unwrap();
        assert!(deletions.contains("a.md"));
        assert!(!PendingDeletions::is_safe("../x") && PendingDeletions::is_safe("a/b.md"));

        let history = NoteHistory::new("j", &dir.path().join("h")).unwrap();
        for i in 0..12 {
            history.record(&format!("v{i}"), "a.md", HistoryReason::Saved, Utc::now() + chrono::Duration::milliseconds(i));
        }
        let versions = history.versions("a.md");
        assert_eq!(versions.len(), NoteHistory::KEEP);
        assert_eq!(history.text(&versions[0]).as_deref(), Some("v11"));
    }
}
