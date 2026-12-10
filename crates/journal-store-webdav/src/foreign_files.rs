//! Text files in the days folder that are not entries, for adopting.
//! These need the server: they are never in the copy.

use async_trait::async_trait;
use journal_store::backend::{entry_adoption, EntryLayout, ForeignFile, ForeignFileStore};
use journal_store::Result;
use url::Url;

use crate::WebDavBackend;

impl WebDavBackend {
    /// The address of a foreign file, if its name is a plain name.
    fn foreign_url(&self, file: &ForeignFile) -> Option<Url> {
        if file.name.is_empty() || file.name.contains('/') || file.name == "." || file.name == ".." {
            return None;
        }
        let mut url = self.collection(&self.arrangement().days_folder);
        url.path_segments_mut().ok()?.pop_if_empty().push(&file.name);
        Some(url)
    }
}

#[async_trait]
impl ForeignFileStore for WebDavBackend {
    async fn foreign_files(&self) -> Result<Vec<ForeignFile>> {
        let dav = self.require_client()?;
        let listed = dav.list(&self.collection(&self.arrangement().days_folder)).await?;
        let mut files: Vec<ForeignFile> = listed
            .into_iter()
            .filter(|r| !r.is_collection)
            .filter_map(|resource| {
                let name = Self::filename_of(&resource.href)?;
                if self.inner.layout.date_for_relative_path(std::slice::from_ref(&name)).is_some()
                    || !entry_adoption::looks_like_text(&name)
                {
                    return None;
                }
                Some(ForeignFile { name, byte_count: resource.content_length, modified_at: resource.last_modified })
            })
            .collect();
        files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(files)
    }

    async fn foreign_file_text(&self, file: &ForeignFile) -> Result<Option<String>> {
        let Some(url) = self.foreign_url(file) else { return Ok(None) };
        let dav = self.require_client()?;
        Ok(dav.get_data(&url).await.ok().and_then(|f| String::from_utf8(f.data).ok()))
    }

    async fn remove_foreign_file(&self, file: &ForeignFile) -> Result<()> {
        let Some(url) = self.foreign_url(file) else { return Ok(()) };
        self.require_client()?.delete(&url).await
    }
}
