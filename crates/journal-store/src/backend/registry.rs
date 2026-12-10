//! Kinds of backend, and the registry that turns a configuration into one.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;

use super::{
    BackendDescriptor, BackendKind, BackendSettings, BackendSettingsSchema, FieldKind, JournalBackend,
    JournalStoreError, Result, StorageFolderListing, StorageProvider,
};
use crate::configuration::{InMemorySecretStore, SecretStore};

/// What a kind of backend says about itself, for the "add a journal" screen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BackendKindInfo {
    /// Its registered name.
    pub kind: BackendKind,
    /// Its name for people.
    pub display_name: String,
    /// A line about it.
    pub summary: String,
    /// The settings it asks for.
    pub settings_schema: BackendSettingsSchema,
    /// Whether it can be used on this platform.
    pub is_available: bool,
}

/// A kind of backend: how to describe it, and how to make one.
///
/// The Rust counterpart of Swift's `JournalBackendType` protocol, whose
/// requirements are all `static`. Implemented by a unit struct per backend
/// (for example `LocalFolderKind`) and handed to
/// [`BackendRegistry::register`].
#[async_trait]
pub trait JournalBackendType: Send + Sync + 'static {
    /// The registered name.
    fn kind(&self) -> BackendKind;
    /// The name for people.
    fn display_name(&self) -> String;
    /// A line about it.
    fn summary(&self) -> String;
    /// The settings it asks for.
    fn settings_schema(&self) -> BackendSettingsSchema;

    /// Whether it can be used on this platform.
    fn is_available(&self) -> bool {
        true
    }

    /// Makes a backend from settings.
    fn make(&self, settings: &BackendSettings, secrets: Arc<dyn SecretStore>) -> Result<Arc<dyn JournalBackend>>;

    /// The settings that belong to the account rather than one journal.
    fn provider_keys(&self) -> Vec<String> {
        self.settings_schema().fields.into_iter().filter(|f| !f.describes_the_journal).map(|f| f.key).collect()
    }

    /// The account settings that identify the account (no secrets).
    fn account_identity_keys(&self) -> Vec<String> {
        self.settings_schema()
            .fields
            .into_iter()
            .filter(|f| !f.describes_the_journal && f.kind != FieldKind::Secret)
            .map(|f| f.key)
            .collect()
    }

    /// A journal's full settings, from its provider's settings, its path in
    /// the provider, and its own settings. The default allows only the
    /// provider's root: such a backend holds one journal.
    fn settings_for_provider(
        &self,
        provider: &BackendSettings,
        path: &str,
        journal_settings: &BackendSettings,
    ) -> Result<BackendSettings> {
        if path.split('/').any(|c| !c.is_empty()) {
            return Err(JournalStoreError::invalid("path", "cannot be inside this kind of storage; it holds one journal"));
        }
        Ok(provider.merging(journal_settings))
    }

    /// The folders at `path` in a provider, for browsing.
    async fn folders(
        &self,
        _provider: &BackendSettings,
        _path: &str,
        _secrets: Arc<dyn SecretStore>,
    ) -> Result<StorageFolderListing> {
        Err(JournalStoreError::Unsupported("browsing its folders".to_owned()))
    }

    /// The kind's info.
    fn info(&self) -> BackendKindInfo {
        BackendKindInfo {
            kind: self.kind(),
            display_name: self.display_name(),
            summary: self.summary(),
            settings_schema: self.settings_schema(),
            is_available: self.is_available(),
        }
    }
}

/// The kinds of backend this build knows, and the secret store they share.
#[derive(Clone)]
pub struct BackendRegistry {
    types: HashMap<BackendKind, Arc<dyn JournalBackendType>>,
    /// Where credentials are kept.
    pub secrets: Arc<dyn SecretStore>,
}

impl Default for BackendRegistry {
    fn default() -> Self {
        Self::new(Arc::new(InMemorySecretStore::default()))
    }
}

impl BackendRegistry {
    /// An empty registry using `secrets`.
    pub fn new(secrets: Arc<dyn SecretStore>) -> Self {
        Self { types: HashMap::new(), secrets }
    }

    /// Adds a kind of backend (replacing one of the same name).
    pub fn register(&mut self, backend: impl JournalBackendType) {
        self.types.insert(backend.kind(), Arc::new(backend));
    }

    /// The registered kinds, by display name.
    pub fn available_kinds(&self) -> Vec<BackendKindInfo> {
        let mut kinds: Vec<BackendKindInfo> = self.types.values().map(|t| t.info()).collect();
        kinds.sort_by(|a, b| a.display_name.cmp(&b.display_name));
        kinds
    }

    /// A kind's info.
    pub fn info(&self, kind: &BackendKind) -> Option<BackendKindInfo> {
        self.types.get(kind).map(|t| t.info())
    }

    /// A kind's settings schema.
    pub fn schema(&self, kind: &BackendKind) -> Option<BackendSettingsSchema> {
        self.types.get(kind).map(|t| t.settings_schema())
    }

    fn registration(&self, kind: &BackendKind) -> Result<&Arc<dyn JournalBackendType>> {
        self.types.get(kind).ok_or_else(|| JournalStoreError::UnknownBackendKind(kind.clone()))
    }

    /// Makes the backend a journal describes, after checking its required
    /// settings are all there.
    pub fn make_backend(&self, descriptor: &BackendDescriptor) -> Result<Arc<dyn JournalBackend>> {
        let registration = self.registration(&descriptor.kind)?;
        check_required(&registration.settings_schema(), &descriptor.settings)?;
        registration.make(&descriptor.settings, self.secrets.clone())
    }

    /// Makes the backend for the journal at `path` in `provider`.
    pub fn make_backend_in_provider(
        &self,
        provider: &StorageProvider,
        path: &str,
        journal_settings: &BackendSettings,
    ) -> Result<Arc<dyn JournalBackend>> {
        let registration = self.registration(&provider.kind)?;
        let composed = registration.settings_for_provider(&provider.settings, path, journal_settings)?;
        check_required(&registration.settings_schema(), &composed)?;
        registration.make(&composed, self.secrets.clone())
    }

    /// The full settings of the journal at `path` in `provider`.
    pub fn composed_settings(
        &self,
        provider: &StorageProvider,
        path: &str,
        journal_settings: &BackendSettings,
    ) -> Result<BackendSettings> {
        self.registration(&provider.kind)?.settings_for_provider(&provider.settings, path, journal_settings)
    }

    /// The folders at `path` in `provider`.
    pub fn folders<'a>(&'a self, provider: &'a StorageProvider, path: &'a str) -> BoxFuture<'a, Result<StorageFolderListing>> {
        Box::pin(async move {
            let registration = self.registration(&provider.kind)?;
            registration.folders(&provider.settings, &StorageFolderListing::normalised(path), self.secrets.clone()).await
        })
    }

    /// A kind's account keys: all of them, and those identifying the account.
    pub fn provider_keys(&self, kind: &BackendKind) -> Option<(Vec<String>, Vec<String>)> {
        self.types.get(kind).map(|t| (t.provider_keys(), t.account_identity_keys()))
    }

    /// A new journal of `kind`, with the kind's default settings.
    pub fn new_descriptor(&self, kind: &BackendKind) -> Option<BackendDescriptor> {
        self.types.get(kind).map(|t| BackendDescriptor::new(kind.clone(), t.settings_schema().defaults()))
    }
}

/// Fails with the first required field `settings` lacks.
fn check_required(schema: &BackendSettingsSchema, settings: &BackendSettings) -> Result<()> {
    match schema.missing_required_fields(settings).first() {
        Some(field) => Err(JournalStoreError::invalid(field.title.clone(), "has not been set")),
        None => Ok(()),
    }
}
