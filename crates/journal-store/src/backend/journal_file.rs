//! One JSON file that may hold both a journal's settings and a repository's
//! manifest.
//!
//! A folder that is a journal *and* holds other journals keeps both in its
//! `.journal.json`: the journal's own keys at the top, the repository under
//! `"repository"`. Reading takes each part out; writing replaces one part and
//! keeps every other key -- including ones a newer app wrote.

use serde_json::{Map, Value};

use super::{JournalSettings, ManifestJournal, RepositoryManifest, Result};

/// The key the repository section is kept under.
pub const REPOSITORY_KEY: &str = "repository";

/// The keys that belong to the journal's own settings.
pub(crate) const JOURNAL_KEYS: [&str; 5] = ["name", "pagesEnabled", "symbol", "tint", "fields"];

/// The journal settings in a file's bytes, if it has any journal key.
pub fn journal_settings(data: Option<&[u8]>) -> Option<JournalSettings> {
    let object = object(data?)?;
    if !JOURNAL_KEYS.iter().any(|k| object.contains_key(*k)) {
        return None;
    }
    Some(JournalSettings::from_object(&object))
}

/// The repository manifest in a file's bytes, if it has one.
pub fn repository(data: Option<&[u8]>) -> Option<RepositoryManifest> {
    let object = object(data?)?;
    serde_json::from_value(object.get(REPOSITORY_KEY)?.clone()).ok()
}

/// How a call to [`merged`] treats one part of the file.
#[derive(Clone, Debug)]
pub enum Part<T> {
    /// Leave this part as it is.
    Keep,
    /// Replace this part; `None` (or a default value) removes it.
    Set(Option<T>),
}

/// The file's bytes with the journal and/or repository part replaced, every
/// other key kept; `None` when nothing is left (the file should go).
pub fn merged(
    data: Option<&[u8]>,
    journal: Part<JournalSettings>,
    repository: Part<RepositoryManifest>,
) -> Result<Option<Vec<u8>>> {
    let mut object = data.and_then(self::object).unwrap_or_default();
    if let Part::Set(journal) = journal {
        for key in JOURNAL_KEYS {
            object.remove(key);
        }
        if let Some(journal) = journal.filter(|j| !j.is_default()) {
            if let Value::Object(encoded) = serde_json::to_value(&journal)? {
                for key in JOURNAL_KEYS {
                    if let Some(value) = encoded.get(key) {
                        object.insert(key.to_owned(), value.clone());
                    }
                }
            }
        }
    }
    if let Part::Set(repository) = repository {
        match repository.filter(|r| !r.is_empty()) {
            Some(repository) => {
                object.insert(REPOSITORY_KEY.to_owned(), serde_json::to_value(&repository)?);
            }
            None => {
                object.remove(REPOSITORY_KEY);
            }
        }
    }
    if object.is_empty() {
        return Ok(None);
    }
    // A file that has a repository section is a journal file too, which the
    // Swift app recognises by its `fields` key.
    if object.contains_key(REPOSITORY_KEY) && !object.contains_key("fields") {
        object.insert("fields".to_owned(), Value::Object(Map::new()));
    }
    Ok(Some(crate::swift_json::value_to_pretty_sorted(&Value::Object(object))))
}

/// The settings of pages folder `folder`, as the manifest keeps them.
pub fn pages_settings(manifest: Option<&RepositoryManifest>, folder: &str) -> Option<JournalSettings> {
    let manifest = manifest?;
    if folder == manifest.pages_folder.as_deref().unwrap_or("") {
        return manifest.pages.clone();
    }
    manifest.page_folders.as_ref()?.iter().find(|f| f.folder == folder)?.settings.clone()
}

/// `manifest` with the settings of pages folder `folder` replaced.
pub fn setting_pages_settings(settings: Option<&JournalSettings>, manifest: &RepositoryManifest, folder: &str) -> RepositoryManifest {
    let mut copy = manifest.clone();
    let stated = settings.filter(|s| !s.is_default()).cloned();
    if folder == manifest.pages_folder.as_deref().unwrap_or("") {
        copy.pages = stated;
    } else if let Some(entry) = copy.page_folders.as_mut().and_then(|l| l.iter_mut().find(|f| f.folder == folder)) {
        entry.settings = stated;
    } else {
        copy.page_folders.get_or_insert_with(Vec::new).push(ManifestJournal {
            folder: folder.to_owned(),
            name: settings.and_then(|s| s.name.clone()),
            settings: stated,
        });
    }
    copy
}

/// The bytes as a JSON object, if they are one.
fn object(data: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice(data).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unknown_keys_and_adds_fields_beside_a_repository() {
        let original = br#"{"future":1,"name":"Old"}"#;
        let manifest = RepositoryManifest { name: Some("Repo".into()), ..Default::default() };
        let out = merged(Some(original), Part::Keep, Part::Set(Some(manifest))).unwrap().unwrap();
        let value: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["future"], 1);
        assert_eq!(value["name"], "Old");
        assert_eq!(value["repository"]["name"], "Repo");
        assert!(value["fields"].is_object());
        assert_eq!(repository(Some(&out)).unwrap().name.as_deref(), Some("Repo"));
    }

    #[test]
    fn removing_everything_removes_the_file() {
        let out = merged(Some(br#"{"name":"x"}"#), Part::Set(None), Part::Keep).unwrap();
        assert!(out.is_none());
    }
}
