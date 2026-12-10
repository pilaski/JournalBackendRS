//! Where in a journal's folder its days and pages are kept.

use serde::{Deserialize, Serialize};

use super::{AttachmentOwner, BackendSettings, PageNaming};
use crate::model::CalendarDate;
use crate::text::{LinkContext, SubpageNaming};

/// The folders a journal keeps its days and its pages in, relative to the
/// journal's folder. Both empty is the classic layout: everything at the top.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalArrangement {
    /// The folder days live in.
    pub days_folder: Vec<String>,
    /// The folder pages live in.
    pub pages_folder: Vec<String>,
    /// Whether this is a pages-only collection (no days).
    pub is_pages_collection: bool,
}

impl JournalArrangement {
    /// The setting saying what kind of collection a folder is.
    pub const COLLECTION_KEY: &'static str = "collection";
    /// The setting marking the repository's primary pages folder.
    pub const PRIMARY_PAGES_KEY: &'static str = "primaryPages";
    /// The setting naming the days folder.
    pub const DAYS_FOLDER_KEY: &'static str = "daysFolder";
    /// The setting naming the pages folder.
    pub const PAGES_FOLDER_KEY: &'static str = "pagesFolder";

    /// Everything at the top level.
    pub fn top_level() -> Self {
        Self::default()
    }

    /// The arrangement the settings describe.
    pub fn from_settings(settings: &BackendSettings) -> Self {
        Self {
            days_folder: Self::components(settings.text(Self::DAYS_FOLDER_KEY)),
            pages_folder: Self::components(settings.text(Self::PAGES_FOLDER_KEY)),
            is_pages_collection: settings.text(Self::COLLECTION_KEY) == Some("pages"),
        }
    }

    /// Whether days are at the top level.
    pub fn is_top_level(&self) -> bool {
        self.days_folder.is_empty()
    }

    /// The folder page `name` lives in: a day's subpage lives with the days.
    pub fn folder_of_page(&self, name: &str) -> &[String] {
        if Self::is_day_subpage(name) {
            &self.days_folder
        } else {
            &self.pages_folder
        }
    }

    /// The folder an attachment owner's note lives in.
    pub fn folder_of(&self, owner: &AttachmentOwner) -> &[String] {
        match owner {
            AttachmentOwner::Day(_) => &self.days_folder,
            AttachmentOwner::Page(title) => self.folder_of_page(&format!("{title}.md")),
        }
    }

    /// Whether a file named `name` in the days folder (or, with
    /// `in_days_folder` false, the pages folder) belongs to it. When the two
    /// folders are one, everything belongs.
    pub fn owns(&self, name: &str, in_days_folder: bool) -> bool {
        if self.days_folder == self.pages_folder {
            return true;
        }
        Self::belongs_to_a_day(name) == in_days_folder
    }

    /// Whether a page file name is a day's subpage.
    pub fn is_day_subpage(name: &str) -> bool {
        SubpageNaming::day(PageNaming::title(name)).is_some()
    }

    /// Whether a file name starts with a day and the subpage separator.
    pub fn belongs_to_a_day(name: &str) -> bool {
        name.find(SubpageNaming::SEPARATOR)
            .is_some_and(|i| CalendarDate::parse_iso8601(&name[..i]).is_some())
    }

    /// `name` inside `folder`, as a slash path.
    pub fn path(name: &str, folder: &[String]) -> String {
        let mut parts = folder.to_vec();
        parts.push(name.to_owned());
        parts.join("/")
    }

    /// A folder setting's components: no empty, blank or hidden ones.
    pub fn components(path: Option<&str>) -> Vec<String> {
        path.unwrap_or("")
            .split('/')
            .map(crate::text::util::trim_spaces)
            .filter(|c| !c.is_empty() && !c.starts_with('.'))
            .map(str::to_owned)
            .collect()
    }

    /// The link context for a note in `folder`.
    pub fn link_context(&self, folder: Vec<String>) -> LinkContext {
        LinkContext { folder, days_folder: self.days_folder.clone(), pages_folder: self.pages_folder.clone() }
    }
}
