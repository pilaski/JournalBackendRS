//! Where the app keeps its list of journals, providers and caches.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::de::DeserializeOwned;
use serde::Serialize;
use uuid::Uuid;

use crate::backend::{BackendDescriptor, Result, StorageProvider};
use crate::model::EntryDigestCache;
use crate::search::SystemIndexing;

/// The app's own configuration: which journals it has, which providers they
/// live in, the system-search setting, and each journal's digest cache.
///
/// The Swift app keeps this in `UserDefaults`. This crate offers
/// [`JsonFileConfigurationStore`] (a folder of JSON files) and
/// [`InMemoryConfigurationStore`].
pub trait BackendConfigurationStore: Send + Sync {
    /// The journal that was open last.
    fn load_active_descriptor(&self) -> Result<Option<BackendDescriptor>>;
    /// Saves (or clears) the journal that is open.
    fn save_active_descriptor(&self, descriptor: Option<&BackendDescriptor>) -> Result<()>;

    /// Every configured journal. The default is just the active one.
    fn load_journals(&self) -> Result<Vec<BackendDescriptor>> {
        Ok(self.load_active_descriptor()?.into_iter().collect())
    }
    /// Saves every configured journal.
    fn save_journals(&self, _journals: &[BackendDescriptor]) -> Result<()> {
        Ok(())
    }

    /// Every storage provider.
    fn load_providers(&self) -> Result<Vec<StorageProvider>> {
        Ok(Vec::new())
    }
    /// Saves every storage provider.
    fn save_providers(&self, _providers: &[StorageProvider]) -> Result<()> {
        Ok(())
    }

    /// The system-search setting.
    fn load_system_indexing(&self) -> SystemIndexing {
        SystemIndexing::Off
    }
    /// Saves the system-search setting.
    fn save_system_indexing(&self, _setting: SystemIndexing) -> Result<()> {
        Ok(())
    }

    /// A journal's digest cache.
    fn load_digests(&self, _configuration: &Uuid) -> EntryDigestCache {
        EntryDigestCache::default()
    }
    /// Saves a journal's digest cache.
    fn save_digests(&self, _cache: &EntryDigestCache, _configuration: &Uuid) -> Result<()> {
        Ok(())
    }
}

/// Configuration in memory, for tests.
#[derive(Debug, Default)]
pub struct InMemoryConfigurationStore {
    state: Mutex<MemoryState>,
}

#[derive(Debug, Default)]
struct MemoryState {
    descriptor: Option<BackendDescriptor>,
    journals: Option<Vec<BackendDescriptor>>,
    providers: Vec<StorageProvider>,
    indexing: SystemIndexing,
    digests: HashMap<Uuid, EntryDigestCache>,
}

impl InMemoryConfigurationStore {
    /// A store whose active journal is `descriptor`.
    pub fn new(descriptor: Option<BackendDescriptor>) -> Self {
        Self { state: Mutex::new(MemoryState { descriptor, ..Default::default() }) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().expect("configuration lock")
    }
}

impl BackendConfigurationStore for InMemoryConfigurationStore {
    fn load_active_descriptor(&self) -> Result<Option<BackendDescriptor>> {
        Ok(self.state().descriptor.clone())
    }
    fn save_active_descriptor(&self, descriptor: Option<&BackendDescriptor>) -> Result<()> {
        self.state().descriptor = descriptor.cloned();
        Ok(())
    }
    fn load_journals(&self) -> Result<Vec<BackendDescriptor>> {
        let state = self.state();
        Ok(state.journals.clone().unwrap_or_else(|| state.descriptor.clone().into_iter().collect()))
    }
    fn save_journals(&self, journals: &[BackendDescriptor]) -> Result<()> {
        self.state().journals = Some(journals.to_vec());
        Ok(())
    }
    fn load_providers(&self) -> Result<Vec<StorageProvider>> {
        Ok(self.state().providers.clone())
    }
    fn save_providers(&self, providers: &[StorageProvider]) -> Result<()> {
        self.state().providers = providers.to_vec();
        Ok(())
    }
    fn load_system_indexing(&self) -> SystemIndexing {
        self.state().indexing
    }
    fn save_system_indexing(&self, setting: SystemIndexing) -> Result<()> {
        self.state().indexing = setting;
        Ok(())
    }
    fn load_digests(&self, configuration: &Uuid) -> EntryDigestCache {
        self.state().digests.get(configuration).cloned().unwrap_or_default()
    }
    fn save_digests(&self, cache: &EntryDigestCache, configuration: &Uuid) -> Result<()> {
        self.state().digests.insert(*configuration, cache.clone());
        Ok(())
    }
}

/// Configuration as JSON files in a folder:
///
/// - `active.json`, `journals.json`, `providers.json`, `indexing.json`,
/// - `Digests/<uuid>.json` per journal.
///
/// Every write goes through a scratch file and a rename. On load, folders
/// saved inside an earlier app container are moved into `home` when one is
/// given (see [`FolderReference::relocated_into_container`]).
///
/// [`FolderReference::relocated_into_container`]: crate::backend::FolderReference::relocated_into_container
#[derive(Clone, Debug)]
pub struct JsonFileConfigurationStore {
    directory: PathBuf,
    home: Option<PathBuf>,
}

impl JsonFileConfigurationStore {
    /// A store in `directory` (created if missing).
    pub fn new(directory: impl Into<PathBuf>) -> Result<Self> {
        let directory = directory.into();
        fs::create_dir_all(directory.join("Digests"))?;
        Ok(Self { directory, home: None })
    }

    /// The same store, relocating container paths into `home` on load.
    pub fn relocating_into(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        match fs::read(self.directory.join(name)) {
            Ok(data) => Ok(Some(serde_json::from_slice(&data)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn write<T: Serialize + ?Sized>(&self, name: &str, value: &T) -> Result<()> {
        let target = self.directory.join(name);
        let parent = target.parent().unwrap_or(&self.directory).to_path_buf();
        crate::backend::local_store::write_atomically(&parent, &target, &serde_json::to_vec_pretty(value)?)
    }

    fn remove(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.directory.join(name)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    fn relocate(&self, descriptor: &mut BackendDescriptor) -> bool {
        let Some(home) = self.home.as_deref() else { return false };
        relocate_settings(&mut descriptor.settings, home)
    }
}

fn relocate_settings(settings: &mut crate::backend::BackendSettings, home: &Path) -> bool {
    match settings.relocated_into_container(home) {
        Some(moved) => {
            *settings = moved;
            true
        }
        None => false,
    }
}

impl BackendConfigurationStore for JsonFileConfigurationStore {
    fn load_active_descriptor(&self) -> Result<Option<BackendDescriptor>> {
        let mut descriptor: Option<BackendDescriptor> = self.read("active.json")?;
        if let Some(d) = descriptor.as_mut() {
            if self.relocate(d) {
                let _ = self.save_active_descriptor(Some(d));
            }
        }
        Ok(descriptor)
    }

    fn save_active_descriptor(&self, descriptor: Option<&BackendDescriptor>) -> Result<()> {
        match descriptor {
            Some(d) => self.write("active.json", d),
            None => self.remove("active.json"),
        }
    }

    fn load_journals(&self) -> Result<Vec<BackendDescriptor>> {
        let Some(mut journals) = self.read::<Vec<BackendDescriptor>>("journals.json")? else {
            return Ok(self.load_active_descriptor()?.into_iter().collect());
        };
        let mut changed = false;
        for journal in &mut journals {
            changed |= self.relocate(journal);
        }
        if changed {
            let _ = self.save_journals(&journals);
        }
        Ok(journals)
    }

    fn save_journals(&self, journals: &[BackendDescriptor]) -> Result<()> {
        self.write("journals.json", journals)
    }

    fn load_providers(&self) -> Result<Vec<StorageProvider>> {
        let mut providers: Vec<StorageProvider> = self.read("providers.json")?.unwrap_or_default();
        if let Some(home) = self.home.as_deref() {
            let mut changed = false;
            for provider in &mut providers {
                changed |= relocate_settings(&mut provider.settings, home);
            }
            if changed {
                let _ = self.save_providers(&providers);
            }
        }
        Ok(providers)
    }

    fn save_providers(&self, providers: &[StorageProvider]) -> Result<()> {
        self.write("providers.json", providers)
    }

    fn load_system_indexing(&self) -> SystemIndexing {
        self.read("indexing.json").ok().flatten().unwrap_or_default()
    }

    fn save_system_indexing(&self, setting: SystemIndexing) -> Result<()> {
        self.write("indexing.json", &setting)
    }

    fn load_digests(&self, configuration: &Uuid) -> EntryDigestCache {
        self.read(&digest_file(configuration)).ok().flatten().unwrap_or_default()
    }

    fn save_digests(&self, cache: &EntryDigestCache, configuration: &Uuid) -> Result<()> {
        if cache.is_empty() {
            return self.remove(&digest_file(configuration));
        }
        self.write(&digest_file(configuration), cache)
    }
}

fn digest_file(configuration: &Uuid) -> String {
    format!("Digests/{}.json", configuration.hyphenated().to_string().to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendKind, BackendSettings};

    #[test]
    fn json_store_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let store = JsonFileConfigurationStore::new(dir.path()).unwrap();
        let journal = BackendDescriptor::new(BackendKind::new("localFolder"), BackendSettings::default());
        store.save_journals(std::slice::from_ref(&journal)).unwrap();
        assert_eq!(store.load_journals().unwrap(), vec![journal.clone()]);
        store.save_system_indexing(SystemIndexing::FullText).unwrap();
        assert_eq!(store.load_system_indexing(), SystemIndexing::FullText);
        assert!(store.load_digests(&journal.id).is_empty());
    }
}
