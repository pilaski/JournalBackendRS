//! Where a journal keeps its resources (pictures and files).

use super::{AttachmentOwner, BackendSettings, Field, FieldKind, JournalArrangement, SettingValue};
use crate::text::util::{path_extension, percent_decode_or_keep};
use crate::text::SubpageNaming;

/// Where a day's resources go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Placement {
    /// In the resources folder.
    Folder,
    /// Beside the notes they belong to.
    BesideNotes,
    /// Beside notes and pages.
    BesideNotesAndPages,
    /// In the days folder's own `resources` folder.
    OwnFolder,
}

impl Placement {
    /// The stored spelling.
    pub fn raw_value(&self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::BesideNotes => "notes",
            Self::BesideNotesAndPages => "notesAndPages",
            Self::OwnFolder => "own",
        }
    }

    /// Reads the stored spelling.
    pub fn from_raw(raw: &str) -> Option<Self> {
        [Self::Folder, Self::BesideNotes, Self::BesideNotesAndPages, Self::OwnFolder]
            .into_iter()
            .find(|p| p.raw_value() == raw)
    }
}

/// Where a page's resources go.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PagePlacement {
    /// In the resources folder.
    Folder,
    /// Beside the page.
    Beside,
    /// In the pages folder's own `resources` folder.
    OwnFolder,
}

impl PagePlacement {
    /// The stored spelling.
    pub fn raw_value(&self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::Beside => "beside",
            Self::OwnFolder => "own",
        }
    }

    /// Reads the stored spelling.
    pub fn from_raw(raw: &str) -> Option<Self> {
        [Self::Folder, Self::Beside, Self::OwnFolder].into_iter().find(|p| p.raw_value() == raw)
    }
}

/// Where a journal keeps resources, and which paths count as its resources.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AttachmentLocation {
    /// The resources folder, relative to the journal.
    pub subfolder: String,
    /// Where days' resources go.
    pub placement: Placement,
    /// Where pages' resources go.
    pub page_placement: PagePlacement,
    /// Where days and pages are.
    pub arrangement: JournalArrangement,
}

impl Default for AttachmentLocation {
    fn default() -> Self {
        Self::new(Self::DEFAULT_SUBFOLDER, Placement::Folder, None, JournalArrangement::top_level())
    }
}

impl AttachmentLocation {
    /// The resources folder of a journal that never chose one.
    pub const DEFAULT_SUBFOLDER: &'static str = "attachments";
    /// The resources folder of a newly created journal, and the name of a
    /// days or pages folder's own resources folder.
    pub const NEW_JOURNAL_SUBFOLDER: &'static str = "resources";
    /// The setting for days' placement.
    pub const PLACEMENT_KEY: &'static str = "resourcePlacement";
    /// The setting for pages' placement.
    pub const PAGE_PLACEMENT_KEY: &'static str = "pageResourcePlacement";

    /// The schema field for days' placement.
    pub fn placement_field() -> Field {
        Field::new(Self::PLACEMENT_KEY, "Resources", FieldKind::Text)
            .help("In the resources folder, or beside the note or page they belong to.")
            .optional()
            .default_value(SettingValue::Text(Placement::Folder.raw_value().to_owned()))
            .describing_the_journal()
    }

    /// The schema field for pages' placement.
    pub fn page_placement_field() -> Field {
        Field::new(Self::PAGE_PLACEMENT_KEY, "Resources of Pages", FieldKind::Text)
            .help("In the resources folder, beside the page, or in the pages' own folder.")
            .optional()
            .describing_the_journal()
    }

    /// A location; with no page placement, pages follow days' "beside notes
    /// and pages", or the folder.
    pub fn new(subfolder: &str, placement: Placement, page_placement: Option<PagePlacement>, arrangement: JournalArrangement) -> Self {
        Self {
            subfolder: cleaned(subfolder),
            placement,
            page_placement: page_placement.unwrap_or(if placement == Placement::BesideNotesAndPages {
                PagePlacement::Beside
            } else {
                PagePlacement::Folder
            }),
            arrangement,
        }
    }

    /// The location the settings describe; the resources folder is under
    /// `folder_key`.
    pub fn from_settings(settings: &BackendSettings, folder_key: &str) -> Self {
        Self::new(
            settings.text(folder_key).unwrap_or(Self::DEFAULT_SUBFOLDER),
            settings.text(Self::PLACEMENT_KEY).and_then(Placement::from_raw).unwrap_or(Placement::Folder),
            settings.text(Self::PAGE_PLACEMENT_KEY).and_then(PagePlacement::from_raw),
            JournalArrangement::from_settings(settings),
        )
    }

    /// The same, with another resources folder.
    pub fn with_subfolder(&self, subfolder: &str) -> Self {
        Self::new(subfolder, self.placement, Some(self.page_placement), self.arrangement.clone())
    }

    /// Whether `owner`'s resources go beside it.
    pub fn is_beside(&self, owner: &AttachmentOwner) -> bool {
        match owner {
            AttachmentOwner::Day(_) => matches!(self.placement, Placement::BesideNotes | Placement::BesideNotesAndPages),
            AttachmentOwner::Page(_) => self.page_placement == PagePlacement::Beside,
        }
    }

    /// The own resources folder's name.
    pub fn own_folder_name(&self) -> &'static str {
        Self::NEW_JOURNAL_SUBFOLDER
    }

    /// The folder `owner`'s resources go in (when not beside it).
    pub fn folder_for(&self, owner: &AttachmentOwner) -> Vec<String> {
        let own = |mut folder: Vec<String>| {
            folder.push(self.own_folder_name().to_owned());
            folder
        };
        match owner {
            AttachmentOwner::Day(_) if self.placement == Placement::OwnFolder => own(self.arrangement.days_folder.clone()),
            AttachmentOwner::Page(_) if self.page_placement == PagePlacement::OwnFolder => {
                own(self.arrangement.folder_of(owner).to_vec())
            }
            _ => self.components(),
        }
    }

    /// The journal path of a resource named `filename` for `owner`.
    pub fn path_for(&self, filename: &str, owner: &AttachmentOwner) -> String {
        if self.is_beside(owner) {
            self.beside_path(filename, owner)
        } else {
            JournalArrangement::path(filename, &self.folder_for(owner))
        }
    }

    /// Every folder resources may be in: the resources folder, and the days'
    /// and pages' own folders.
    pub fn resource_folders(&self) -> Vec<Vec<String>> {
        let mut folders = vec![self.components()];
        for base in [&self.arrangement.days_folder, &self.arrangement.pages_folder] {
            let mut own = base.clone();
            own.push(self.own_folder_name().to_owned());
            if !folders.contains(&own) {
                folders.push(own);
            }
        }
        folders
    }

    /// Whether a bare file name is a resource kept beside a note: it carries
    /// the subpage separator and is not Markdown.
    pub fn is_beside_resource(name: &str) -> bool {
        if name.contains('/') || name.starts_with('.') || !name.contains(SubpageNaming::SEPARATOR) {
            return false;
        }
        let ext = path_extension(name).to_lowercase();
        !ext.is_empty() && ext != "md" && ext != "markdown"
    }

    /// `name` beside `owner`'s note.
    pub fn beside_path(&self, name: &str, owner: &AttachmentOwner) -> String {
        JournalArrangement::path(name, self.arrangement.folder_of(owner))
    }

    /// Whether a journal path is a resource kept beside a note, in the folder
    /// that note's kind lives in.
    pub fn is_beside_resource_path(&self, path: &str) -> bool {
        let mut segments: Vec<String> = path.split('/').filter(|s| !s.is_empty() && *s != ".").map(str::to_owned).collect();
        let Some(name) = segments.pop() else { return false };
        if !Self::is_beside_resource(&name) {
            return false;
        }
        (segments == self.arrangement.days_folder && self.arrangement.owns(&name, true))
            || (segments == self.arrangement.pages_folder && self.arrangement.owns(&name, false))
    }

    /// The resources folder's components.
    pub fn components(&self) -> Vec<String> {
        if self.subfolder.is_empty() {
            Vec::new()
        } else {
            self.subfolder.split('/').map(str::to_owned).collect()
        }
    }

    /// The Markdown path of `filename` in the resources folder.
    pub fn markdown_path(&self, filename: &str) -> String {
        if self.subfolder.is_empty() {
            filename.to_owned()
        } else {
            format!("{}/{filename}", self.subfolder)
        }
    }

    /// Whether a Markdown path is one of this journal's resources.
    pub fn holds(&self, path: &str) -> bool {
        if !Self::is_contained(path) {
            return false;
        }
        let decoded = percent_decode_or_keep(path);
        if self.is_beside_resource_path(&decoded) {
            return true;
        }
        let segments: Vec<String> = decoded.split('/').filter(|s| !s.is_empty() && *s != ".").map(str::to_owned).collect();
        if segments.is_empty() {
            return false;
        }
        self.resource_folders().contains(&segments[..segments.len() - 1].to_vec())
    }

    /// Whether a path stays inside the journal: relative, not a URL, and
    /// never climbing above its start.
    pub fn is_contained(path: &str) -> bool {
        if path.is_empty() || path.starts_with('/') || path.starts_with('~') || path.contains("://") {
            return false;
        }
        let decoded = percent_decode_or_keep(path);
        if decoded.starts_with('/') || decoded.starts_with('~') {
            return false;
        }
        let mut depth: i32 = 0;
        for component in decoded.split('/').filter(|c| !c.is_empty()) {
            match component {
                "." => continue,
                ".." => {
                    depth -= 1;
                    if depth < 0 {
                        return false;
                    }
                }
                _ => depth += 1,
            }
        }
        depth > 0
    }
}

/// A folder setting cleaned of blank, `.` and `..` components.
fn cleaned(raw: &str) -> String {
    raw.trim().split('/').filter(|c| !c.is_empty() && *c != "." && *c != "..").collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CalendarDate;

    #[test]
    fn paths_and_holding() {
        let location = AttachmentLocation::default();
        let day = AttachmentOwner::Day(CalendarDate::new(2026, 1, 2));
        assert_eq!(location.path_for("a.png", &day), "attachments/a.png");
        assert!(location.holds("attachments/a.png"));
        assert!(location.holds("resources/a.png"));
        assert!(!location.holds("../attachments/a.png"));
        assert!(location.holds("2026-01-02___a.png"));
        let beside = AttachmentLocation::new("res", Placement::BesideNotes, None, JournalArrangement::top_level());
        assert_eq!(beside.path_for("2026-01-02___a.png", &day), "2026-01-02___a.png");
    }
}
