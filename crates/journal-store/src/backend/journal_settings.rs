//! What a journal says about itself, in its own folder: `.journal.json`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{BackendDescriptor, BackendSettingsSchema, Result, SettingValue};

/// The settings that travel with a journal: its name, icon, colour, whether
/// it keeps pages, and the backend fields that describe the journal rather
/// than the account (see [`Field::describes_the_journal`](super::Field)).
///
/// Kept in the journal's folder as `.journal.json`, so a journal opened on
/// another device, or by another app, looks the same there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JournalSettings {
    /// The journal's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether it keeps pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages_enabled: Option<bool>,
    /// Its icon.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Its colour.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
    /// Backend fields describing the journal, where they differ from the
    /// field's default.
    pub fields: BTreeMap<String, SettingValue>,
}

impl JournalSettings {
    /// The file a journal's settings are kept in.
    pub const FILE_NAME: &'static str = ".journal.json";

    /// What `descriptor` says about the journal, under `schema`.
    pub fn describing(descriptor: &BackendDescriptor, schema: Option<&BackendSettingsSchema>) -> Self {
        let name = descriptor.name.as_deref().map(crate::text::util::trim_spaces).filter(|n| !n.is_empty());
        let mut fields = BTreeMap::new();
        for field in schema.map(|s| s.fields.as_slice()).unwrap_or_default() {
            if !field.describes_the_journal {
                continue;
            }
            let Some(value) = descriptor.settings.get(&field.key) else { continue };
            if Some(value) == field.default_value.as_ref() {
                continue;
            }
            fields.insert(field.key.clone(), value.clone());
        }
        Self {
            name: name.map(str::to_owned),
            pages_enabled: descriptor.keeps_pages().then_some(true),
            symbol: descriptor.symbol.clone(),
            tint: descriptor.tint.clone(),
            fields,
        }
    }

    /// Whether the settings say nothing.
    pub fn is_default(&self) -> bool {
        self.name.is_none() && self.pages_enabled.is_none() && self.symbol.is_none() && self.tint.is_none() && self.fields.is_empty()
    }

    /// `descriptor` with what these settings say laid over it.
    pub fn applied(&self, descriptor: &BackendDescriptor, schema: Option<&BackendSettingsSchema>) -> BackendDescriptor {
        let mut result = descriptor.clone();
        if let Some(name) = self.name.as_ref().filter(|n| !n.trim().is_empty()) {
            result.name = Some(name.clone());
        }
        if let Some(pages) = self.pages_enabled {
            result.pages_enabled = Some(pages);
        }
        if let Some(symbol) = self.symbol.as_ref().filter(|s| !s.is_empty()) {
            result.symbol = Some(symbol.clone());
        }
        if let Some(tint) = self.tint.as_ref().filter(|t| !t.is_empty()) {
            result.tint = Some(tint.clone());
        }
        for field in schema.map(|s| s.fields.as_slice()).unwrap_or_default() {
            if field.describes_the_journal {
                if let Some(value) = self.fields.get(&field.key) {
                    result.settings.set(field.key.clone(), Some(value.clone()));
                }
            }
        }
        result
    }

    /// The settings as `.journal.json` bytes, in the Swift app's format.
    pub fn encoded(&self) -> Result<Vec<u8>> {
        Ok(crate::swift_json::to_pretty_sorted(self)?)
    }

    /// Reads `.journal.json` bytes, leniently: a field of the wrong type is
    /// skipped rather than failing the whole file, so a file written by a
    /// newer app with a value this one does not understand still gives the
    /// journal its name.
    pub fn decoded(data: &[u8]) -> Option<Self> {
        let Value::Object(object) = serde_json::from_slice::<Value>(data).ok()? else { return None };
        Some(Self::from_object(&object))
    }

    /// Reads the settings from a parsed JSON object, leniently.
    pub(crate) fn from_object(object: &serde_json::Map<String, Value>) -> Self {
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_owned);
        let mut fields = BTreeMap::new();
        if let Some(Value::Object(values)) = object.get("fields") {
            for (key, value) in values {
                if let Ok(parsed) = serde_json::from_value::<SettingValue>(value.clone()) {
                    fields.insert(key.clone(), parsed);
                }
            }
        }
        Self {
            name: text("name"),
            pages_enabled: object.get("pagesEnabled").and_then(Value::as_bool),
            symbol: text("symbol"),
            tint: text("tint"),
            fields,
        }
    }
}

impl<'de> Deserialize<'de> for JournalSettings {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Object(object) => Ok(Self::from_object(&object)),
            _ => Err(serde::de::Error::custom("journal settings must be an object")),
        }
    }
}

/// A backend that keeps a journal's settings with the journal.
#[async_trait]
pub trait JournalSettingsStore: Send + Sync {
    /// The journal's settings, if it has any.
    async fn journal_settings(&self) -> Option<JournalSettings>;
    /// Saves the journal's settings.
    async fn write_journal_settings(&self, settings: &JournalSettings) -> Result<()>;
    /// Removes the journal's settings file.
    async fn remove_journal_settings(&self) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_like_the_swift_app() {
        let settings = JournalSettings { name: Some("Work".into()), ..Default::default() };
        let text = String::from_utf8(settings.encoded().unwrap()).unwrap();
        assert_eq!(text, "{\n  \"fields\" : {},\n  \"name\" : \"Work\"\n}");
    }

    #[test]
    fn reads_leniently() {
        let parsed = JournalSettings::decoded(br#"{"name":"A","pagesEnabled":"yes","fields":{"x":{"text":{"_0":"y"}},"bad":1}}"#).unwrap();
        assert_eq!(parsed.name.as_deref(), Some("A"));
        assert_eq!(parsed.pages_enabled, None);
        assert_eq!(parsed.fields.len(), 1);
    }
}
