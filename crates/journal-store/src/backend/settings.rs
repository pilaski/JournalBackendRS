//! A backend's settings: values, the schema that describes them, and the
//! descriptor that names a configured journal.
//!
//! The serialised shapes follow Swift's synthesised `Codable`, so settings
//! written by either implementation read in the other:
//!
//! - [`SettingValue`] as `{"text":{"_0":"…"}}` (one key, the case name),
//! - [`BackendKind`] as `{"rawValue":"…"}`,
//! - [`BackendSettings`] as `{"values":{…}}`,
//! - URLs as strings, bookmarks as base64, UUIDs as upper-case strings.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use url::Url;
use uuid::Uuid;

use super::{JournalStoreError, Result};

/// The name a backend registers under: `localFolder`, `webdav`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BackendKind {
    /// The kind's stable name.
    #[serde(rename = "rawValue")]
    pub raw_value: String,
}

impl BackendKind {
    /// A kind named `raw`.
    pub fn new(raw: impl Into<String>) -> Self {
        Self { raw_value: raw.into() }
    }
}

impl fmt::Display for BackendKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw_value)
    }
}

impl From<&str> for BackendKind {
    fn from(raw: &str) -> Self {
        Self::new(raw)
    }
}

/// One setting's value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum SettingValue {
    /// Free text.
    Text(String),
    /// An address.
    Url(Url),
    /// On or off.
    Flag(bool),
    /// A whole number.
    Number(i64),
    /// A folder on this device.
    Folder(FolderReference),
    /// A credential, by reference: the value itself lives in a
    /// [`SecretStore`](crate::configuration::SecretStore).
    Secret(SecretRef),
}

impl SettingValue {
    /// The text, if this is text.
    pub fn text_value(&self) -> Option<&str> {
        match self {
            Self::Text(v) => Some(v),
            _ => None,
        }
    }

    /// The folder, if this is a folder.
    pub fn folder_value(&self) -> Option<&FolderReference> {
        match self {
            Self::Folder(v) => Some(v),
            _ => None,
        }
    }

    /// The URL, if this is a URL.
    pub fn url_value(&self) -> Option<&Url> {
        match self {
            Self::Url(v) => Some(v),
            _ => None,
        }
    }

    /// The flag, if this is a flag.
    pub fn flag_value(&self) -> Option<bool> {
        match self {
            Self::Flag(v) => Some(*v),
            _ => None,
        }
    }

    /// The number, if this is a number.
    pub fn number_value(&self) -> Option<i64> {
        match self {
            Self::Number(v) => Some(*v),
            _ => None,
        }
    }

    /// The secret reference, if this is one.
    pub fn secret_value(&self) -> Option<&SecretRef> {
        match self {
            Self::Secret(v) => Some(v),
            _ => None,
        }
    }
}

/// `{"_0": value}`: the payload of a Swift enum case with one unlabelled
/// associated value.
#[derive(Serialize, Deserialize)]
struct Payload<T> {
    #[serde(rename = "_0")]
    value: T,
}

impl Serialize for SettingValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Self::Text(v) => map.serialize_entry("text", &Payload { value: v })?,
            Self::Url(v) => map.serialize_entry("url", &Payload { value: v.as_str() })?,
            Self::Flag(v) => map.serialize_entry("flag", &Payload { value: v })?,
            Self::Number(v) => map.serialize_entry("number", &Payload { value: v })?,
            Self::Folder(v) => map.serialize_entry("folder", &Payload { value: v })?,
            Self::Secret(v) => map.serialize_entry("secret", &Payload { value: v })?,
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for SettingValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ValueVisitor;
        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = SettingValue;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a setting value: an object with one key naming its case")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<SettingValue, A::Error> {
                let key: String = map.next_key()?.ok_or_else(|| de::Error::custom("empty setting value"))?;
                let value = match key.as_str() {
                    "text" => SettingValue::Text(map.next_value::<Payload<String>>()?.value),
                    "url" => {
                        let text = map.next_value::<Payload<String>>()?.value;
                        SettingValue::Url(Url::parse(&text).map_err(de::Error::custom)?)
                    }
                    "flag" => SettingValue::Flag(map.next_value::<Payload<bool>>()?.value),
                    "number" => SettingValue::Number(map.next_value::<Payload<i64>>()?.value),
                    "folder" => SettingValue::Folder(map.next_value::<Payload<FolderReference>>()?.value),
                    "secret" => SettingValue::Secret(map.next_value::<Payload<SecretRef>>()?.value),
                    other => return Err(de::Error::unknown_variant(other, &["text", "url", "flag", "number", "folder", "secret"])),
                };
                Ok(value)
            }
        }
        deserializer.deserialize_map(ValueVisitor)
    }
}

/// A folder on this device, and what it takes to get back into it.
///
/// On Apple platforms a sandboxed app keeps access to a user-chosen folder
/// through a *security-scoped bookmark*. Elsewhere a path is a path; the
/// bookmark is carried along untouched (so settings round-trip between the
/// Swift and Rust implementations) but never used.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FolderReference {
    /// The folder, as a `file:` URL.
    pub url: Url,
    /// An opaque Apple bookmark, if one was minted.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::swift_json::base64_data::option")]
    pub bookmark: Option<Vec<u8>>,
    /// A path below `url` the journal is in, for a journal inside a storage
    /// provider's folder: only the chosen folder has a bookmark.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub subpath: String,
}

impl FolderReference {
    /// A reference to a local path.
    pub fn from_path(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let path = path.as_ref();
        let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
        let url = Url::from_directory_path(&absolute)
            .map_err(|_| JournalStoreError::invalid("folder", format!("{} is not a usable path", absolute.display())))?;
        Ok(Self { url, bookmark: None, subpath: String::new() })
    }

    /// The journal's own folder: `resolved`, or `subpath` inside it.
    pub fn folder_inside(&self, resolved: &std::path::Path) -> std::path::PathBuf {
        self.subpath.split('/').filter(|s| !s.is_empty()).fold(resolved.to_path_buf(), |p, c| p.join(c))
    }

    /// The local path of the folder the reference names (before `subpath`).
    pub fn path(&self) -> Option<std::path::PathBuf> {
        self.url.to_file_path().ok()
    }

    /// The local path of the journal's own folder.
    ///
    /// That is `url` itself: `subpath` only says where the journal is inside
    /// the folder a *bookmark* names (see [`folder_inside`](Self::folder_inside)),
    /// and `url` already points at the journal. This mirrors the Swift
    /// version off Apple platforms, where bookmarks are never resolved.
    pub fn resolved_path(&self) -> Option<std::path::PathBuf> {
        self.path()
    }

    /// The folder's name, for showing.
    pub fn display_name(&self) -> String {
        let path = self.url.path().trim_end_matches('/');
        let name = path.rsplit('/').next().unwrap_or("");
        let decoded = crate::text::util::percent_decode_or_keep(name);
        if decoded.is_empty() {
            self.url.path().to_owned()
        } else {
            decoded
        }
    }

    /// The same folder inside `home`, where `url` was inside an earlier
    /// container of the same app (`…/Application/<uuid>/…`); `None` for any
    /// other path.
    ///
    /// An iOS app's container id changes when a backup is restored onto a
    /// new phone; the files come along and a saved path does not. Only for a
    /// `home` that is itself a container root, which is how an iOS app lives;
    /// anywhere else a path is a path, and this returns `None`.
    pub fn relocated_into_container(url: &Url, home: &std::path::Path) -> Option<Url> {
        if url.scheme() != "file" {
            return None;
        }
        let parts: Vec<String> = url.to_file_path().ok()?.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let home_parts: Vec<String> = home.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        fn container(parts: &[String]) -> Option<usize> {
            let index = parts.iter().rposition(|p| p == "Application")?;
            let id = parts.get(index + 1)?;
            Uuid::parse_str(id).ok()?;
            Some(index + 1)
        }
        let home_id = container(&home_parts)?;
        if home_id != home_parts.len() - 1 {
            return None;
        }
        let id = container(&parts)?;
        if parts[id] == home_parts[home_id] {
            return None;
        }
        let moved = parts[id + 1..].iter().fold(home.to_path_buf(), |p, c| p.join(c));
        Url::from_directory_path(moved).ok()
    }
}

/// A credential, by name. The value lives in a secret store.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SecretRef {
    /// The key the secret is stored under.
    pub key: String,
}

impl SecretRef {
    /// A reference to the secret stored under `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self { key: key.into() }
    }
}

/// A backend's settings: values by key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BackendSettings {
    values: BTreeMap<String, SettingValue>,
}

impl BackendSettings {
    /// Settings holding `values`.
    pub fn new(values: BTreeMap<String, SettingValue>) -> Self {
        Self { values }
    }

    /// The value for `key`.
    pub fn get(&self, key: &str) -> Option<&SettingValue> {
        self.values.get(key)
    }

    /// Sets (or, with `None`, removes) the value for `key`.
    pub fn set(&mut self, key: impl Into<String>, value: Option<SettingValue>) {
        let key = key.into();
        match value {
            Some(value) => {
                self.values.insert(key, value);
            }
            None => {
                self.values.remove(&key);
            }
        }
    }

    /// Sets the value for `key`, builder style.
    pub fn with(mut self, key: impl Into<String>, value: SettingValue) -> Self {
        self.values.insert(key.into(), value);
        self
    }

    /// The keys that have values.
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.values.keys()
    }

    /// Whether no setting has a value.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// These settings with `others` laid over them.
    pub fn merging(&self, others: &BackendSettings) -> BackendSettings {
        let mut values = self.values.clone();
        values.extend(others.values.clone());
        Self { values }
    }

    /// The value for `key`, or an `InvalidConfiguration` error saying why it
    /// is needed.
    pub fn require(&self, key: &str, reason: &str) -> Result<&SettingValue> {
        self.values.get(key).ok_or_else(|| JournalStoreError::invalid(key, reason))
    }

    /// The text for `key`, if it is text.
    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(SettingValue::text_value)
    }

    /// These settings with bookmark-less folders inside an earlier app
    /// container moved into `home` (see
    /// [`FolderReference::relocated_into_container`]); `None` if nothing
    /// moved.
    pub fn relocated_into_container(&self, home: &std::path::Path) -> Option<BackendSettings> {
        let mut changed = false;
        let mut moved = self.values.clone();
        for (key, value) in &self.values {
            let SettingValue::Folder(reference) = value else { continue };
            if reference.bookmark.is_some() {
                continue;
            }
            if let Some(url) = FolderReference::relocated_into_container(&reference.url, home) {
                moved.insert(
                    key.clone(),
                    SettingValue::Folder(FolderReference { url, bookmark: None, subpath: reference.subpath.clone() }),
                );
                changed = true;
            }
        }
        changed.then_some(Self { values: moved })
    }
}

/// What kind of control a setting needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// A folder picker.
    Folder,
    /// A text field.
    Text,
    /// A URL field.
    Url,
    /// A switch.
    Toggle,
    /// A number field.
    Number,
    /// A password field; the value goes to the secret store.
    Secret,
}

/// One setting a backend asks for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Field {
    /// The key the value is stored under.
    pub key: String,
    /// The label.
    pub title: String,
    /// A line of help, if any.
    pub help: Option<String>,
    /// The control it needs.
    pub kind: FieldKind,
    /// Whether the backend cannot open without it.
    pub is_required: bool,
    /// The value a new configuration starts with.
    pub default_value: Option<SettingValue>,
    /// Whether the setting describes the journal (and so is written into the
    /// journal's own `.journal.json`, travelling with it) rather than the
    /// account or device it is reached through.
    pub describes_the_journal: bool,
    /// The value a *newly created* journal starts with, where it differs
    /// from what an existing journal without the setting means.
    pub new_journal_value: Option<SettingValue>,
}

impl Field {
    /// A required field with no default.
    pub fn new(key: impl Into<String>, title: impl Into<String>, kind: FieldKind) -> Self {
        Self {
            key: key.into(),
            title: title.into(),
            help: None,
            kind,
            is_required: true,
            default_value: None,
            describes_the_journal: false,
            new_journal_value: None,
        }
    }

    /// With a line of help.
    pub fn help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Not required.
    pub fn optional(mut self) -> Self {
        self.is_required = false;
        self
    }

    /// With a default value.
    pub fn default_value(mut self, value: SettingValue) -> Self {
        self.default_value = Some(value);
        self
    }

    /// Describing the journal rather than the account.
    pub fn describing_the_journal(mut self) -> Self {
        self.describes_the_journal = true;
        self
    }

    /// With a value for newly created journals.
    pub fn new_journal_value(mut self, value: SettingValue) -> Self {
        self.new_journal_value = Some(value);
        self
    }
}

/// The settings a backend asks for, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct BackendSettingsSchema {
    /// The fields, in the order they are shown.
    pub fields: Vec<Field>,
}

impl BackendSettingsSchema {
    /// A schema with these fields.
    pub fn new(fields: Vec<Field>) -> Self {
        Self { fields }
    }

    /// A schema with no fields.
    pub fn none() -> Self {
        Self::default()
    }

    /// The field for `key`.
    pub fn field(&self, key: &str) -> Option<&Field> {
        self.fields.iter().find(|f| f.key == key)
    }

    /// The fields' default values.
    pub fn defaults(&self) -> BackendSettings {
        let mut settings = BackendSettings::default();
        for field in &self.fields {
            if let Some(value) = &field.default_value {
                settings.set(field.key.clone(), Some(value.clone()));
            }
        }
        settings
    }

    /// The defaults for a newly created journal.
    pub fn new_journal_defaults(&self) -> BackendSettings {
        let mut settings = self.defaults();
        for field in &self.fields {
            if let Some(value) = &field.new_journal_value {
                settings.set(field.key.clone(), Some(value.clone()));
            }
        }
        settings
    }

    /// The required fields `settings` has no value for.
    pub fn missing_required_fields(&self, settings: &BackendSettings) -> Vec<&Field> {
        self.fields.iter().filter(|f| f.is_required && settings.get(&f.key).is_none()).collect()
    }
}

/// Serde shape of a UUID as Swift writes it: upper case.
pub mod upper_uuid {
    use serde::{Deserialize, Deserializer, Serializer};
    use uuid::Uuid;

    /// Serialises a UUID in upper case.
    pub fn serialize<S: Serializer>(id: &Uuid, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&id.hyphenated().to_string().to_uppercase())
    }

    /// Deserialises a UUID in either case.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Uuid, D::Error> {
        let text = String::deserialize(d)?;
        Uuid::parse_str(&text).map_err(serde::de::Error::custom)
    }

    /// The same, for an optional UUID.
    pub mod option {
        use super::*;
        use serde::Serialize;

        /// Serialises an optional UUID in upper case.
        pub fn serialize<S: Serializer>(id: &Option<Uuid>, s: S) -> Result<S::Ok, S::Error> {
            id.map(|i| i.hyphenated().to_string().to_uppercase()).serialize(s)
        }

        /// Deserialises an optional UUID.
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Uuid>, D::Error> {
            match Option::<String>::deserialize(d)? {
                Some(text) => Uuid::parse_str(&text).map(Some).map_err(serde::de::Error::custom),
                None => Ok(None),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setting_values_use_swift_shape() {
        let value = SettingValue::Text("x".into());
        assert_eq!(serde_json::to_string(&value).unwrap(), r#"{"text":{"_0":"x"}}"#);
        let back: SettingValue = serde_json::from_str(r#"{"flag":{"_0":true}}"#).unwrap();
        assert_eq!(back, SettingValue::Flag(true));
        let folder: SettingValue =
            serde_json::from_str(r#"{"folder":{"_0":{"url":"file:///tmp/j/","subpath":"a/b"}}}"#).unwrap();
        assert_eq!(folder.folder_value().unwrap().subpath, "a/b");
    }

    #[test]
    fn relocates_into_new_container() {
        let home = std::path::Path::new("/var/mobile/Containers/Data/Application/11111111-1111-1111-1111-111111111111");
        let old = Url::parse("file:///var/mobile/Containers/Data/Application/22222222-2222-2222-2222-222222222222/Documents/J/").unwrap();
        let moved = FolderReference::relocated_into_container(&old, home).unwrap();
        assert_eq!(moved.path(), "/var/mobile/Containers/Data/Application/11111111-1111-1111-1111-111111111111/Documents/J/");
        assert!(FolderReference::relocated_into_container(&old, std::path::Path::new("/home/me")).is_none());
    }
}
