//! What a backend can do, so the app can adapt to it.

/// What a backend can do.
///
/// The app reads these rather than asking which kind of backend it has, so a
/// new backend gets the right interface by describing itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BackendCapabilities {
    /// Nothing can be written.
    pub is_read_only: bool,
    /// Entries can be deleted.
    pub supports_deletion: bool,
    /// [`changes`](crate::JournalBackend::changes) reports edits made
    /// elsewhere.
    pub emits_change_notifications: bool,
    /// Writes are checked against the revision they expect to replace.
    pub detects_conflicts: bool,
    /// The journal lives on another machine.
    pub needs_network: bool,
    /// Writes are durable before they are published (Git).
    pub has_publish_step: bool,
    /// The backend can keep pictures and files beside entries.
    pub stores_attachments: bool,
    /// Searching is done by the backend rather than over summaries.
    pub searches_remotely: bool,
}

impl Default for BackendCapabilities {
    fn default() -> Self {
        Self {
            is_read_only: false,
            supports_deletion: true,
            emits_change_notifications: false,
            detects_conflicts: false,
            needs_network: false,
            has_publish_step: false,
            stores_attachments: false,
            searches_remotely: false,
        }
    }
}
