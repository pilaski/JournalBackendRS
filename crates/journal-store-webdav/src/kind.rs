//! The WebDAV kind: its settings schema, how to make one, and browsing a
//! server's folders.

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use journal_store::backend::{
    AttachmentLocation, BackendKind, BackendSettings, BackendSettingsSchema, Field, FieldKind, JournalBackendType,
    SettingValue, StorageFolderListing,
};
use journal_store::configuration::SecretStore;
use journal_store::text::util::{percent_decode_or_keep, percent_encode_path};
use journal_store::{JournalBackend, JournalStoreError, Result};
use url::Url;

use crate::client::WebDavClient;
use crate::{WebDavBackend, WebDavOptions};

/// The WebDAV kind of backend, for a [`BackendRegistry`].
///
/// [`BackendRegistry`]: journal_store::BackendRegistry
#[derive(Clone, Debug, Default)]
pub struct WebDavKind {
    /// Where the backends it makes keep their copies (see
    /// [`WebDavOptions::local_directory`]).
    pub local_directory: Option<PathBuf>,
}

impl WebDavKind {
    /// The setting holding the journal folder's address.
    pub const URL_KEY: &'static str = "url";
    /// The setting holding the username.
    pub const USERNAME_KEY: &'static str = "username";
    /// The setting holding where the password is kept.
    pub const PASSWORD_KEY: &'static str = "password";
    /// The setting allowing plain HTTP.
    pub const ALLOW_INSECURE_KEY: &'static str = "allowInsecure";
    /// The setting holding the resources subfolder.
    pub const ATTACHMENT_FOLDER_KEY: &'static str = "attachmentFolder";

    /// A kind whose backends keep their copies below `directory`.
    pub fn with_local_directory(directory: impl Into<PathBuf>) -> Self {
        Self { local_directory: Some(directory.into()) }
    }

    /// The registered name, as a [`BackendKind`].
    pub fn kind_name() -> BackendKind {
        BackendKind::new(WebDavBackend::KIND)
    }

    /// The settings a WebDAV journal asks for.
    pub fn schema() -> BackendSettingsSchema {
        BackendSettingsSchema::new(vec![
            Field::new(Self::URL_KEY, "Server Folder", FieldKind::Url).help(
                "The full address of the folder to keep entries in, for example \
                 https://cloud.example.com/remote.php/dav/files/you/Journal",
            ),
            Field::new(Self::USERNAME_KEY, "Username", FieldKind::Text),
            Field::new(Self::PASSWORD_KEY, "Password", FieldKind::Secret).help(
                "Stored in the keychain, never alongside the other settings. For Nextcloud or ownCloud, \
                 use an app password rather than your account's.",
            ),
            Field::new(Self::ALLOW_INSECURE_KEY, "Allow plain HTTP", FieldKind::Toggle)
                .help(
                    "Basic authentication sends your password with every request. Over http:// that is \
                     near-cleartext. Leave this off unless the server is on a network you control.",
                )
                .optional()
                .default_value(SettingValue::Flag(false)),
            Field::new(Self::ATTACHMENT_FOLDER_KEY, "Resources Subfolder", FieldKind::Text)
                .help(
                    "Where pictures, PDFs and web pages added to a note are kept, inside the journal folder. \
                     Leave empty to keep them beside the entries themselves. Kept with the journal, so opening \
                     it on another device finds the same folder.",
                )
                .optional()
                .default_value(SettingValue::Text(AttachmentLocation::DEFAULT_SUBFOLDER.to_owned()))
                .describing_the_journal()
                .new_journal_value(SettingValue::Text(AttachmentLocation::NEW_JOURNAL_SUBFOLDER.to_owned())),
            AttachmentLocation::placement_field(),
            AttachmentLocation::page_placement_field(),
        ])
    }

    /// The journal at `path` below the provider's folder: the provider's
    /// address with `path` appended, percent-encoded step by step.
    fn descend(provider: &BackendSettings, path: &str, journal_settings: &BackendSettings) -> Result<BackendSettings> {
        let base = provider
            .get(Self::URL_KEY)
            .and_then(SettingValue::url_value)
            .ok_or_else(|| JournalStoreError::invalid(Self::URL_KEY, "is required"))?;
        let mut composed = provider.merging(journal_settings);
        let steps: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if steps.is_empty() {
            composed.set(Self::URL_KEY, Some(SettingValue::Url(base.clone())));
            return Ok(composed);
        }
        let mut text = base.as_str().trim_end_matches('/').to_owned();
        for step in steps {
            text.push('/');
            text.push_str(&percent_encode_path(step));
        }
        let joined = Url::parse(&text).map_err(|_| JournalStoreError::invalid("path", "does not make an address"))?;
        composed.set(Self::URL_KEY, Some(SettingValue::Url(joined)));
        Ok(composed)
    }

    fn options(&self, settings: &BackendSettings) -> Result<WebDavOptions> {
        let url = settings
            .require(Self::URL_KEY, "no server address has been set")?
            .url_value()
            .ok_or_else(|| JournalStoreError::invalid("Server Folder", "is not a valid address"))?
            .clone();
        let username = settings.require(Self::USERNAME_KEY, "is required")?.text_value().unwrap_or_default().to_owned();
        let password = settings
            .require(Self::PASSWORD_KEY, "is required")?
            .secret_value()
            .ok_or_else(|| JournalStoreError::invalid("Password", "is not stored where a password belongs"))?
            .clone();
        Ok(WebDavOptions {
            root: url,
            username,
            password,
            allows_insecure_transport: settings.get(Self::ALLOW_INSECURE_KEY).and_then(SettingValue::flag_value).unwrap_or(false),
            attachments: AttachmentLocation::from_settings(settings, Self::ATTACHMENT_FOLDER_KEY),
            local_directory: self.local_directory.clone(),
        })
    }
}

#[async_trait]
impl JournalBackendType for WebDavKind {
    fn kind(&self) -> BackendKind {
        Self::kind_name()
    }

    fn display_name(&self) -> String {
        "WebDAV Server".to_owned()
    }

    fn summary(&self) -> String {
        "Markdown files in a folder on a WebDAV server — Nextcloud, ownCloud, or any other.".to_owned()
    }

    fn settings_schema(&self) -> BackendSettingsSchema {
        Self::schema()
    }

    fn make(&self, settings: &BackendSettings, secrets: Arc<dyn SecretStore>) -> Result<Arc<dyn JournalBackend>> {
        Ok(Arc::new(WebDavBackend::new(self.options(settings)?, secrets)))
    }

    fn settings_for_provider(
        &self,
        provider: &BackendSettings,
        path: &str,
        journal_settings: &BackendSettings,
    ) -> Result<BackendSettings> {
        Self::descend(provider, path, journal_settings)
    }

    async fn folders(&self, provider: &BackendSettings, path: &str, secrets: Arc<dyn SecretStore>) -> Result<StorageFolderListing> {
        let composed = Self::descend(provider, path, &BackendSettings::default())?;
        let address = composed
            .get(Self::URL_KEY)
            .and_then(SettingValue::url_value)
            .filter(|u| matches!(u.scheme(), "http" | "https"))
            .ok_or_else(|| JournalStoreError::invalid("Server Folder", "must be an http:// or https:// address"))?
            .clone();
        let allows_http = composed.get(Self::ALLOW_INSECURE_KEY).and_then(SettingValue::flag_value) == Some(true);
        if address.scheme() == "http" && !allows_http {
            return Err(JournalStoreError::invalid(
                "Server Folder",
                "is plain HTTP. Use https://, or turn on \"Allow plain HTTP\".",
            ));
        }
        let username = composed.get(Self::USERNAME_KEY).and_then(SettingValue::text_value).unwrap_or_default();
        let password = composed
            .get(Self::PASSWORD_KEY)
            .and_then(SettingValue::secret_value)
            .and_then(|r| secrets.secret(r).ok().flatten())
            .filter(|p| !p.is_empty())
            .ok_or_else(|| JournalStoreError::AuthenticationRequired {
                reason: "No password is saved for this storage yet.".to_owned(),
            })?;
        let mut folder = address;
        if !folder.path().ends_with('/') {
            let with_slash = format!("{}/", folder.path());
            folder.set_path(&with_slash);
        }
        let resources = WebDavClient::new(username, &password).list(&folder).await?;
        let own = trimmed(folder.path());
        let names: Vec<(String, bool)> = resources
            .into_iter()
            .filter_map(|resource| {
                let path = Url::parse(&resource.href).map(|u| u.path().to_owned()).unwrap_or(resource.href.clone());
                let path = trimmed(&path);
                if path == own {
                    return None;
                }
                let name = path.rsplit('/').next()?.to_owned();
                Some((percent_decode_or_keep(&name), resource.is_collection))
            })
            .collect();
        Ok(StorageFolderListing::reading(&names, path))
    }
}

/// A path without leading, trailing or doubled slashes.
fn trimmed(path: &str) -> String {
    path.split('/').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/")
}
