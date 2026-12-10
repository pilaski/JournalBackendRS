//! Pictures and files kept with the journal on the server.
//!
//! Like day files, a stored file is held and sent; while the server cannot
//! be reached it waits in the outbox and is served from the copy.

use async_trait::async_trait;
use chrono::Utc;
use journal_store::backend::{
    attachment_naming, AttachmentLocation, AttachmentOwner, AttachmentReference, AttachmentStore, JournalArrangement,
    StoredAttachment,
};
use journal_store::{CalendarDate, JournalStoreError, Result};
use std::collections::BTreeSet;

use crate::multistatus::DavResource;
use crate::WebDavBackend;

impl WebDavBackend {
    /// Stores `data` in `folder` under a dated random name.
    async fn store_in_folder(&self, data: &[u8], preferred_name: &str, date: CalendarDate, folder: &[String]) -> Result<AttachmentReference> {
        let filename = attachment_naming::filename(preferred_name, date, attachment_naming::random_suffix);
        let markdown_path = JournalArrangement::path(&filename, folder);
        let path = Self::deletion_key(&markdown_path);
        let reference = AttachmentReference { markdown_path, stored_name: filename.clone(), byte_count: data.len() as u64 };
        let Some(dav) = self.live_client() else {
            self.hold(data, &path);
            if let Some(mirror) = self.mirror() {
                let _ = mirror.store(data, &path, None, Some(Utc::now()));
            }
            return Ok(reference);
        };
        let mut components = Vec::new();
        for component in folder {
            components.push(component.clone());
            dav.make_collection(&self.collection(&components)).await?;
        }
        let etag = dav.put_data(data, &self.url_for_path(&path), Self::content_type_for_path(&filename), None, None).await?;
        if let Some(mirror) = self.mirror() {
            let _ = mirror.store(data, &path, etag.as_deref(), Some(Utc::now()));
        }
        Ok(reference)
    }

    /// Holds `data` for a contained Markdown path, and sends it if the
    /// server is there.
    async fn hold_and_send(&self, data: &[u8], markdown_path: &str) -> Result<()> {
        let path = Self::deletion_key(markdown_path);
        self.hold(data, &path);
        if let Some(mirror) = self.mirror() {
            let _ = mirror.store(data, &path, None, Some(Utc::now()));
        }
        if self.live_client().is_none() {
            return Ok(());
        }
        match self.send(&path, None).await {
            Err(error) if !error.is_transient() => Err(error),
            _ => Ok(()),
        }
    }

    /// The resources the copy knows, for listing without the server.
    fn attachments_known_to_the_copy(&self) -> Vec<StoredAttachment> {
        let Some(mirror) = self.mirror() else { return Vec::new() };
        let attachments = self.attachments();
        let mut known: Vec<StoredAttachment> = mirror
            .known_paths()
            .into_iter()
            .filter(|path| attachments.holds(path))
            .filter(|path| path.rsplit('/').next().is_some_and(|n| !n.starts_with('.')))
            .filter(|path| !self.is_queued_for_deletion(&Self::deletion_key(path)))
            .map(|path| {
                let record = mirror.record(&path);
                StoredAttachment {
                    byte_count: record.as_ref().map(|r| r.byte_count),
                    modified_at: record.and_then(|r| r.modified),
                    markdown_path: path,
                }
            })
            .collect();
        known.sort_by(|a, b| a.markdown_path.cmp(&b.markdown_path));
        known
    }
}

#[async_trait]
impl AttachmentStore for WebDavBackend {
    async fn store(&self, data: &[u8], preferred_name: &str, date: CalendarDate) -> Result<AttachmentReference> {
        let folder = self.attachments().components();
        self.store_in_folder(data, preferred_name, date, &folder).await
    }

    async fn store_for(&self, data: &[u8], preferred_name: &str, owner: &AttachmentOwner) -> Result<AttachmentReference> {
        let attachments = self.attachments();
        if !attachments.is_beside(owner) {
            return self.store_in_folder(data, preferred_name, owner.date(), &attachments.folder_for(owner)).await;
        }
        let known: BTreeSet<String> = self.mirror().map(|m| m.known_paths().into_iter().collect()).unwrap_or_default();
        let filename = attachment_naming::beside_name(preferred_name, owner, |name| {
            let path = attachments.beside_path(name, owner);
            known.contains(&path) || self.pending_data(&path).is_some()
        });
        let path = attachments.beside_path(&filename, owner);
        self.write_attachment(data, &path).await?;
        Ok(AttachmentReference { markdown_path: path, stored_name: filename, byte_count: data.len() as u64 })
    }

    async fn write_attachment(&self, data: &[u8], markdown_path: &str) -> Result<()> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Err(JournalStoreError::Unsupported("writing a file outside the journal".to_owned()));
        }
        self.hold_and_send(data, markdown_path).await
    }

    async fn attachment(&self, markdown_path: &str) -> Result<Option<Vec<u8>>> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Ok(None);
        }
        Ok(self.read_data(&Self::deletion_key(markdown_path)).await.ok().flatten())
    }

    async fn replace_attachment(&self, markdown_path: &str, data: &[u8]) -> Result<()> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Err(JournalStoreError::Unsupported("replacing a file outside the journal".to_owned()));
        }
        self.hold_and_send(data, markdown_path).await
    }

    async fn remove_attachment(&self, markdown_path: &str) -> Result<()> {
        if !AttachmentLocation::is_contained(markdown_path) {
            return Err(JournalStoreError::Unsupported("deleting a file outside the journal".to_owned()));
        }
        self.delete_at(&Self::deletion_key(markdown_path)).await;
        Ok(())
    }

    async fn stored_attachments(&self) -> Result<Vec<StoredAttachment>> {
        let Some(dav) = self.reconnect().await else {
            let known = self.attachments_known_to_the_copy();
            if known.is_empty() {
                self.require_client()?;
            }
            return Ok(known);
        };
        let attachments = self.attachments();
        let arrangement = &attachments.arrangement;

        // Resources kept beside notes.
        let mut beside_folders = vec![arrangement.pages_folder.clone()];
        if arrangement.days_folder != arrangement.pages_folder {
            beside_folders.push(arrangement.days_folder.clone());
        }
        let mut beside = Vec::new();
        for folder in &beside_folders {
            for (_, resource) in self.listing_of(folder, &dav).await? {
                if resource.is_collection {
                    continue;
                }
                let Some(name) = Self::filename_of(&resource.href) else { continue };
                let path = JournalArrangement::path(&name, folder);
                if attachments.is_beside_resource_path(&path) && !self.is_queued_for_deletion(&path) {
                    beside.push(stored(path, &resource));
                }
            }
        }

        // Resources in the resources folders, a few levels down.
        let mut folders: std::collections::VecDeque<Vec<String>> = attachments.resource_folders().into();
        let deepest = attachments.resource_folders().iter().map(Vec::len).max().unwrap_or(0) + 3;
        let mut visited = BTreeSet::new();
        let mut listed: Vec<(Vec<String>, DavResource)> = Vec::new();
        while let Some(folder) = folders.pop_front() {
            if !visited.insert(folder.clone()) {
                continue;
            }
            let found = self.listing_of(&folder, &dav).await?;
            if !folder.is_empty() && folder.len() < deepest {
                for (_, resource) in found.iter().filter(|(_, r)| r.is_collection) {
                    // A listing includes the folder itself.
                    let href = resource.href.strip_suffix('/').unwrap_or(&resource.href);
                    let decoded = journal_store::text::util::percent_decode_or_keep(href);
                    if decoded.ends_with(&format!("/{}", folder.join("/"))) {
                        continue;
                    }
                    let Some(name) = Self::filename_of(&resource.href).filter(|n| !n.starts_with('.')) else { continue };
                    let mut child = folder.clone();
                    child.push(name);
                    if !visited.contains(&child) {
                        folders.push_back(child);
                    }
                }
            }
            listed.extend(found);
        }
        let mut in_folder: Vec<StoredAttachment> = listed
            .into_iter()
            .filter(|(_, r)| !r.is_collection)
            .filter_map(|(folder, resource)| {
                let name = Self::filename_of(&resource.href).filter(|n| !n.starts_with('.'))?;
                let markdown_path = JournalArrangement::path(&name, &folder);
                (!self.is_queued_for_deletion(&Self::deletion_key(&markdown_path))).then(|| stored(markdown_path, &resource))
            })
            .collect();
        let known: BTreeSet<String> = in_folder.iter().map(|s| s.markdown_path.clone()).collect();
        in_folder.extend(beside.into_iter().filter(|s| !known.contains(&s.markdown_path)));
        in_folder.sort_by(|a, b| a.markdown_path.cmp(&b.markdown_path));
        Ok(in_folder)
    }
}

fn stored(markdown_path: String, resource: &DavResource) -> StoredAttachment {
    StoredAttachment { markdown_path, byte_count: resource.content_length, modified_at: resource.last_modified }
}
