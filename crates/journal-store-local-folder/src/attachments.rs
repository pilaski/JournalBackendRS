//! Pictures and files kept with the journal.

use std::collections::{HashSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use journal_store::backend::{
    attachment_naming, AttachmentLocation, AttachmentOwner, AttachmentReference, AttachmentStore, JournalArrangement,
    StoredAttachment,
};
use journal_store::text::util::percent_decode_or_keep;
use journal_store::{CalendarDate, JournalStoreError, Result};
use url::Url;

use crate::backend::Inner;
use crate::coordination::is_placeholder;
use crate::LocalFolderBackend;

impl LocalFolderBackend {
    /// Stores `data` in `folder` under a dated random name.
    fn store_in_folder(&self, data: &[u8], preferred_name: &str, date: CalendarDate, folder: &[String]) -> Result<AttachmentReference> {
        let filename = attachment_naming::filename(preferred_name, date, attachment_naming::random_suffix);
        let directory = self.inner.directory(folder)?;
        fs::create_dir_all(&directory).map_err(|e| JournalStoreError::LocationUnavailable {
            reason: format!("The pictures folder could not be created. {e}"),
        })?;
        self.inner.coordinated_write(data, &directory.join(&filename))
            .map_err(|e| JournalStoreError::storage(format!("{filename} could not be saved. {e}")))?;
        Ok(AttachmentReference {
            markdown_path: JournalArrangement::path(&filename, folder),
            stored_name: filename,
            byte_count: data.len() as u64,
        })
    }

    /// The journal file a Markdown path names, if it stays inside the
    /// journal once symbolic links are followed.
    fn resolved_attachment_path(&self, markdown_path: &str) -> Result<Option<PathBuf>> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Ok(None);
        }
        let root = self.inner.require_folder()?;
        let decoded = percent_decode_or_keep(markdown_path);
        let path = decoded.split('/').filter(|c| !c.is_empty() && *c != ".").fold(root.clone(), |p, c| p.join(c));
        let resolved_root = resolve(&root);
        let resolved = resolve(&path);
        Ok((resolved.starts_with(&resolved_root) && resolved != resolved_root).then_some(resolved))
    }
}

/// `path` with symbolic links followed as far as it exists, and `..`
/// removed from the rest.
fn resolve(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.file_name().map(|n| n.to_os_string()), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => break,
        }
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for name in rest.into_iter().rev() {
        resolved.push(name);
    }
    let mut normal = PathBuf::new();
    for component in resolved.components() {
        match component {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other.as_os_str()),
        }
    }
    normal
}

/// A stored attachment for the file at `path`.
fn stored(markdown_path: String, path: &Path) -> StoredAttachment {
    let meta = fs::metadata(path).ok();
    StoredAttachment {
        markdown_path,
        byte_count: meta.as_ref().map(fs::Metadata::len),
        modified_at: meta.and_then(|m| m.modified().ok()).map(DateTime::<Utc>::from),
    }
}

#[async_trait]
impl AttachmentStore for LocalFolderBackend {
    async fn store(&self, data: &[u8], preferred_name: &str, date: CalendarDate) -> Result<AttachmentReference> {
        let folder = self.inner.attachments().components();
        self.store_in_folder(data, preferred_name, date, &folder)
    }

    async fn store_for(&self, data: &[u8], preferred_name: &str, owner: &AttachmentOwner) -> Result<AttachmentReference> {
        let attachments = self.inner.attachments();
        if !attachments.is_beside(owner) {
            return self.store_in_folder(data, preferred_name, owner.date(), &attachments.folder_for(owner));
        }
        let root = self.inner.directory(attachments.arrangement.folder_of(owner))?;
        let filename = attachment_naming::beside_name(preferred_name, owner, |name| root.join(name).exists());
        self.inner.coordinated_write(data, &root.join(&filename))
            .map_err(|e| JournalStoreError::storage(format!("{filename} could not be saved. {e}")))?;
        Ok(AttachmentReference {
            markdown_path: attachments.beside_path(&filename, owner),
            stored_name: filename,
            byte_count: data.len() as u64,
        })
    }

    async fn write_attachment(&self, data: &[u8], markdown_path: &str) -> Result<()> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Err(JournalStoreError::Unsupported("writing a file outside the journal".to_owned()));
        }
        let root = self.inner.require_folder()?;
        let decoded = percent_decode_or_keep(markdown_path);
        let path = decoded.split('/').filter(|c| !c.is_empty() && *c != ".").fold(root, |p, c| p.join(c));
        self.inner.coordinated_write(data, &path)
    }

    async fn attachment(&self, markdown_path: &str) -> Result<Option<Vec<u8>>> {
        match self.resolved_attachment_path(markdown_path)? {
            Some(path) => self.read_document(&path).await,
            None => Ok(None),
        }
    }

    async fn attachment_url(&self, markdown_path: &str) -> Option<Url> {
        let path = self.resolved_attachment_path(markdown_path).ok()??;
        if !path.exists() {
            let _ = is_placeholder(&path);
            return None;
        }
        Url::from_file_path(path).ok()
    }

    async fn replace_attachment(&self, markdown_path: &str, data: &[u8]) -> Result<()> {
        match self.resolved_attachment_path(markdown_path)? {
            Some(path) if path.exists() => self.inner.coordinated_write(data, &path),
            _ => Err(JournalStoreError::Unsupported("replacing a file that is not there".to_owned())),
        }
    }

    async fn remove_attachment(&self, markdown_path: &str) -> Result<()> {
        let path = self
            .resolved_attachment_path(markdown_path)?
            .ok_or_else(|| JournalStoreError::Unsupported("deleting a file outside the journal".to_owned()))?;
        if !path.exists() {
            return Ok(());
        }
        self.inner
            .coordinated_remove(&path)
            .map_err(|e| JournalStoreError::storage(format!("{markdown_path} could not be deleted. {e}")))
    }

    async fn stored_attachments(&self) -> Result<Vec<StoredAttachment>> {
        let inner = &self.inner;
        let root = inner.require_folder()?;
        let attachments = inner.attachments();
        let arrangement = &attachments.arrangement;

        // Resources kept beside notes.
        let mut beside_folders = vec![arrangement.pages_folder.clone()];
        if arrangement.days_folder != arrangement.pages_folder {
            beside_folders.push(arrangement.days_folder.clone());
        }
        let mut beside = Vec::new();
        for folder in &beside_folders {
            let Ok(directory) = inner.directory(folder) else { continue };
            for name in Inner::names_in(&directory).unwrap_or_default() {
                let path = JournalArrangement::path(&name, folder);
                if attachments.is_beside_resource_path(&path) {
                    beside.push(stored(path.clone(), &root.join(&path)));
                }
            }
        }

        // Resources in the resources folders, a few levels down.
        let resource_folders = attachments.resource_folders();
        let deepest = resource_folders.iter().map(Vec::len).max().unwrap_or(0);
        let mut queue: VecDeque<Vec<String>> = resource_folders.into_iter().collect();
        let mut visited = HashSet::new();
        let mut in_folder = Vec::new();
        while let Some(folder) = queue.pop_front() {
            if !visited.insert(folder.clone()) {
                continue;
            }
            let directory = inner.directory(&folder)?;
            if !directory.exists() {
                continue;
            }
            let names = Inner::names_in(&directory).map_err(|e| JournalStoreError::LocationUnavailable { reason: e.to_string() })?;
            for name in names.into_iter().filter(|n| !n.starts_with('.')) {
                let path = directory.join(&name);
                if path.is_dir() {
                    // Never descend from the journal's top (that would list
                    // every note), and only a few levels below a resources
                    // folder.
                    if !folder.is_empty() && folder.len() < deepest + 3 {
                        let mut child = folder.clone();
                        child.push(name);
                        queue.push_back(child);
                    }
                    continue;
                }
                in_folder.push(stored(JournalArrangement::path(&name, &folder), &path));
            }
        }

        let known: HashSet<String> = in_folder.iter().map(|s| s.markdown_path.clone()).collect();
        in_folder.extend(beside.into_iter().filter(|s| !known.contains(&s.markdown_path)));
        in_folder.sort_by(|a, b| a.markdown_path.cmp(&b.markdown_path));
        Ok(in_folder)
    }
}
