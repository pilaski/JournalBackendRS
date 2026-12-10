//! A configured journal, the storage provider (account) it may live in, and
//! the one-off migration from the former to the latter.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::settings::upper_uuid;
use super::{BackendKind, BackendKindInfo, BackendSettings, BackendSettingsSchema, FieldKind, JournalArrangement};

/// One configured journal: which backend, with which settings, and how the
/// app shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackendDescriptor {
    /// The backend kind.
    pub kind: BackendKind,
    /// The backend's settings.
    pub settings: BackendSettings,
    /// The name the user gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Whether the journal keeps pages besides days.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages_enabled: Option<bool>,
    /// An SF Symbol (or other icon) name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// A colour name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
    /// The storage provider the journal lives in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "upper_uuid::option")]
    pub provider_id: Option<Uuid>,
    /// The journal's path inside its provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The journal's stable identity.
    #[serde(with = "upper_uuid")]
    pub id: Uuid,
}

impl BackendDescriptor {
    /// A new journal of `kind` with `settings` and a fresh id.
    pub fn new(kind: BackendKind, settings: BackendSettings) -> Self {
        Self {
            kind,
            settings,
            name: None,
            pages_enabled: None,
            symbol: None,
            tint: None,
            provider_id: None,
            path: None,
            id: Uuid::new_v4(),
        }
    }

    /// Whether the journal keeps pages.
    pub fn keeps_pages(&self) -> bool {
        self.pages_enabled.unwrap_or(false)
    }

    /// The name to show: the user's, else the folder or server path, else
    /// the kind's name.
    pub fn display_name(&self, info: Option<&BackendKindInfo>) -> String {
        if let Some(name) = self.name.as_deref().filter(|n| !n.trim().is_empty()) {
            return name.to_owned();
        }
        if let Some(place) = self.place_name(info.map(|i| &i.settings_schema)) {
            return place;
        }
        info.map_or_else(|| self.kind.raw_value.clone(), |i| i.display_name.clone())
    }

    fn place_name(&self, schema: Option<&BackendSettingsSchema>) -> Option<String> {
        let schema = schema?;
        for field in schema.fields.iter().filter(|f| f.kind == FieldKind::Folder) {
            if let Some(folder) = self.settings.get(&field.key).and_then(|v| v.folder_value()) {
                return Some(folder.display_name());
            }
        }
        for field in schema.fields.iter().filter(|f| f.kind == FieldKind::Url) {
            if let Some(url) = self.settings.get(&field.key).and_then(|v| v.url_value()) {
                let last = url.path().trim_end_matches('/').rsplit('/').next().unwrap_or("");
                if !last.is_empty() {
                    return Some(crate::text::util::percent_decode_or_keep(last));
                }
                return Some(url.host_str().map_or_else(|| url.to_string(), str::to_owned));
            }
        }
        None
    }

    /// Where the journal is, in a line: the folder name, `host/path`, or the
    /// first text setting that names a place.
    pub fn location_summary(&self, schema: Option<&BackendSettingsSchema>) -> Option<String> {
        let schema = schema?;
        for field in schema.fields.iter().filter(|f| f.kind == FieldKind::Folder) {
            if let Some(folder) = self.settings.get(&field.key).and_then(|v| v.folder_value()) {
                return Some(folder.display_name());
            }
        }
        for field in schema.fields.iter().filter(|f| f.kind == FieldKind::Url) {
            if let Some(url) = self.settings.get(&field.key).and_then(|v| v.url_value()) {
                let Some(host) = url.host_str() else { return Some(url.to_string()) };
                let path = url.path();
                return Some(if path.is_empty() || path == "/" { host.to_owned() } else { format!("{host}{path}") });
            }
        }
        for field in schema.fields.iter().filter(|f| f.kind == FieldKind::Text && !is_not_a_location(&f.key)) {
            if let Some(text) = self.settings.text(&field.key).filter(|t| !t.is_empty()) {
                return Some(text.to_owned());
            }
        }
        None
    }
}

/// Text settings that are folders *inside* a journal, not its location.
pub(crate) fn is_not_a_location(key: &str) -> bool {
    key == "attachmentFolder" || key == JournalArrangement::DAYS_FOLDER_KEY || key == JournalArrangement::PAGES_FOLDER_KEY
}

/// An account or place that holds journals: a WebDAV server with its
/// credentials, a folder that holds several journal folders.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StorageProvider {
    /// The provider's stable identity.
    #[serde(with = "upper_uuid")]
    pub id: Uuid,
    /// The backend kind.
    pub kind: BackendKind,
    /// The name the user gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The account's settings (those not describing one journal).
    pub settings: BackendSettings,
}

impl StorageProvider {
    /// A provider of `kind` with `settings` and a fresh id.
    pub fn new(kind: BackendKind, settings: BackendSettings) -> Self {
        Self { id: Uuid::new_v4(), kind, name: None, settings }
    }

    /// Whether `other` is the same account: the same kind, and the same
    /// values for every key in `keys`.
    pub fn is_same_account(&self, other: &StorageProvider, keys: &[String]) -> bool {
        self.kind == other.kind && keys.iter().all(|k| self.settings.get(k) == other.settings.get(k))
    }
}

/// Moving journals configured on their own onto storage providers.
pub mod storage_provider_migration {
    use std::collections::HashMap;

    use super::*;

    /// The keys that make up a kind's account.
    #[derive(Clone, Debug)]
    pub struct KindKeys {
        /// Every account setting.
        pub provider: Vec<String>,
        /// The account settings that identify it (no secrets).
        pub identity: Vec<String>,
    }

    /// What the migration would do.
    #[derive(Clone, Debug, PartialEq)]
    pub struct MigrationResult {
        /// The providers, existing and new.
        pub providers: Vec<StorageProvider>,
        /// The journals, each now pointing at a provider where it could.
        pub journals: Vec<BackendDescriptor>,
        /// Journals left as they were, and why.
        pub left_alone: Vec<(Uuid, String)>,
    }

    /// Plans moving each journal without a provider onto one: the existing
    /// provider for the same account, or a new one made from the journal's
    /// account settings.
    pub fn plan(
        journals: &[BackendDescriptor],
        existing: &[StorageProvider],
        keys: &HashMap<BackendKind, KindKeys>,
        name: impl Fn(&BackendDescriptor) -> Option<String>,
    ) -> MigrationResult {
        let mut providers = existing.to_vec();
        let mut migrated = Vec::new();
        let mut left_alone = Vec::new();
        for journal in journals {
            if journal.provider_id.is_some() {
                migrated.push(journal.clone());
                continue;
            }
            let Some(kinds) = keys.get(&journal.kind) else {
                left_alone.push((journal.id, format!("this build has no {} backend", journal.kind)));
                migrated.push(journal.clone());
                continue;
            };
            let mut account = BackendSettings::default();
            for key in &kinds.provider {
                if let Some(value) = journal.settings.get(key) {
                    account.set(key.clone(), Some(value.clone()));
                }
            }
            if account.is_empty() {
                left_alone.push((journal.id, "it has no settings that name an account".to_owned()));
                migrated.push(journal.clone());
                continue;
            }
            let mut candidate = StorageProvider::new(journal.kind.clone(), account);
            candidate.name = name(journal);
            let provider_id = match providers.iter().find(|p| p.is_same_account(&candidate, &kinds.identity)) {
                Some(found) => found.id,
                None => {
                    let id = candidate.id;
                    providers.push(candidate);
                    id
                }
            };
            let mut moved = journal.clone();
            moved.provider_id = Some(provider_id);
            moved.path = None;
            migrated.push(moved);
        }
        MigrationResult { providers, journals: migrated, left_alone }
    }
}
