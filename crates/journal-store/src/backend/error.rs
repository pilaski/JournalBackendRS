//! The one error type every backend speaks.

use crate::backend::BackendKind;
use crate::model::{CalendarDate, EntryId, EntryRevision};

/// Everything that can go wrong in the storage layer, in terms the app can
/// act on.
///
/// Backends translate their own failures (I/O errors, HTTP statuses) into
/// these, so the app has one vocabulary to show messages and choose a
/// recovery from, whatever the journal is stored on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum JournalStoreError {
    /// There is no entry with this id.
    #[error("There is no entry {0}.")]
    EntryNotFound(EntryId),
    /// An entry for this day already exists.
    #[error("There is already an entry for {0}.")]
    EntryAlreadyExists(CalendarDate),
    /// The entry changed somewhere else since it was read.
    #[error("This entry was changed somewhere else since it was opened.")]
    Conflict {
        /// The revision the write expected to replace.
        expected: Option<EntryRevision>,
        /// The revision actually found.
        actual: Option<EntryRevision>,
    },
    /// A setting is missing or wrong.
    #[error("{field}: {reason}")]
    InvalidConfiguration {
        /// The setting's title or key.
        field: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The journal's folder cannot be reached.
    #[error("The journal folder is unavailable. {reason}")]
    LocationUnavailable {
        /// Why, for the user.
        reason: String,
    },
    /// The server wants (other) credentials.
    #[error("{reason}")]
    AuthenticationRequired {
        /// Why, for the user.
        reason: String,
    },
    /// The server cannot be reached right now.
    #[error("{reason}")]
    Unreachable {
        /// Why, for the user.
        reason: String,
    },
    /// The backend was used before `open` or after `close`.
    #[error("The journal is not open.")]
    NotOpen,
    /// The backend cannot do this at all.
    #[error("This journal does not support {0}.")]
    Unsupported(String),
    /// No backend of this kind is registered.
    #[error("Unknown storage type '{0}'.")]
    UnknownBackendKind(BackendKind),
    /// The file is not UTF-8 text.
    #[error("The file for {0} is not valid UTF-8 text.")]
    NotUtf8(EntryId),
    /// Anything else, with a message worth showing.
    #[error("{0}")]
    StorageFailure(String),
}

/// What the app can offer to do about an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Recovery {
    /// Try again later; it may work then.
    Retry,
    /// Ask for credentials.
    Authenticate,
    /// Send the user to the journal's settings.
    Reconfigure,
    /// Nothing to offer.
    None,
}

impl JournalStoreError {
    /// What the app can offer to do about this error.
    pub fn recovery(&self) -> Recovery {
        match self {
            Self::Unreachable { .. } => Recovery::Retry,
            Self::AuthenticationRequired { .. } => Recovery::Authenticate,
            Self::LocationUnavailable { .. } | Self::InvalidConfiguration { .. } | Self::UnknownBackendKind(_) => {
                Recovery::Reconfigure
            }
            _ => Recovery::None,
        }
    }

    /// Whether the same call may succeed if tried again later.
    pub fn is_transient(&self) -> bool {
        self.recovery() == Recovery::Retry
    }

    /// Whether a journal that failed to open this way may still be shown from
    /// a local copy. Not for credentials or configuration: those mean the
    /// copy may not be the user's to show, or not the right one.
    pub fn allows_opening_from_a_copy(&self) -> bool {
        !matches!(
            self,
            Self::AuthenticationRequired { .. } | Self::InvalidConfiguration { .. } | Self::UnknownBackendKind(_)
        )
    }

    /// Shorthand for [`StorageFailure`](Self::StorageFailure).
    pub fn storage(message: impl Into<String>) -> Self {
        Self::StorageFailure(message.into())
    }

    /// Shorthand for [`InvalidConfiguration`](Self::InvalidConfiguration).
    pub fn invalid(field: impl Into<String>, reason: impl Into<String>) -> Self {
        Self::InvalidConfiguration { field: field.into(), reason: reason.into() }
    }
}

impl From<std::io::Error> for JournalStoreError {
    fn from(error: std::io::Error) -> Self {
        Self::StorageFailure(error.to_string())
    }
}

impl From<serde_json::Error> for JournalStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::StorageFailure(error.to_string())
    }
}

/// The result type of the storage layer.
pub type Result<T, E = JournalStoreError> = std::result::Result<T, E>;
