//! Security-scoped bookmarks, file coordination and iCloud downloads: the
//! Swift `SecurityScopedFolder` and `LocalFolderCoordination`, over objc2.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use block2::StackBlock;
use journal_store::backend::FolderReference;
use journal_store::{JournalStoreError, Result};
use journal_store_local_folder::{FileOperation, FolderAccess, PlainFolderAccess, ResolvedFolder};
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::AllocAnyThread;
use objc2_foundation::{
    NSData, NSFileCoordinator, NSFileCoordinatorReadingOptions, NSFileCoordinatorWritingOptions, NSFileManager,
    NSString, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions, NSURL,
};

/// Bookmark options. "Security scope" is a macOS spelling; on iOS the plain
/// options are the security-scoped ones (as in the Swift version).
#[cfg(target_os = "macos")]
const CREATION: NSURLBookmarkCreationOptions = NSURLBookmarkCreationOptions::WithSecurityScope;
#[cfg(target_os = "macos")]
const RESOLUTION: NSURLBookmarkResolutionOptions = NSURLBookmarkResolutionOptions::WithSecurityScope;
#[cfg(not(target_os = "macos"))]
const CREATION: NSURLBookmarkCreationOptions = NSURLBookmarkCreationOptions(0);
#[cfg(not(target_os = "macos"))]
const RESOLUTION: NSURLBookmarkResolutionOptions = NSURLBookmarkResolutionOptions(0);

/// Folder access as an Apple app needs it: bookmarks resolved and their scope
/// held while the journal is open, every read and write coordinated, and
/// iCloud asked to download placeholders.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppleFolderAccess;

impl FolderAccess for AppleFolderAccess {
    /// Resolves the reference's bookmark (a reference without one is used by
    /// path) and starts its security scope, which ends when the journal
    /// closes. A stale bookmark is re-minted and handed back to be saved.
    fn resolve(&self, reference: &FolderReference) -> Result<ResolvedFolder> {
        let Some(bookmark) = &reference.bookmark else { return PlainFolderAccess.resolve(reference) };
        let data = NSData::with_bytes(bookmark);
        let mut is_stale = Bool::NO;
        // SAFETY: `is_stale` outlives the call, which only writes a BOOL to it.
        let resolved = unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(&data, RESOLUTION, None, &mut is_stale)
        }
        .map_err(|_| JournalStoreError::LocationUnavailable {
            reason: "It may have been moved or deleted. Choose it again in Settings.".to_owned(),
        })?;

        // The scope has to be started before the folder is touched.
        // SAFETY: a plain message to a URL we own a reference to.
        let accessing = unsafe { resolved.startAccessingSecurityScopedResource() };
        let bookmarked = path_of(&resolved).ok_or_else(|| JournalStoreError::LocationUnavailable {
            reason: "It is not a folder on this device. Choose it again in Settings.".to_owned(),
        })?;

        // Re-minted from the folder the bookmark named (not the journal's
        // subfolder): that grant is the one other journals in the same
        // provider folder share.
        let refreshed = if is_stale.as_bool() {
            resolved
                .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(CREATION, None, None)
                .ok()
                .map(|fresh| FolderReference { bookmark: Some(fresh.to_vec()), ..reference.clone() })
        } else {
            None
        };
        if refreshed.is_some() {
            tracing::info!("re-minted a stale folder bookmark");
        }

        Ok(ResolvedFolder {
            path: reference.folder_inside(&bookmarked),
            refreshed,
            // Stopped on the URL the scope was started on, exactly once.
            access: accessing.then(|| Box::new(SecurityScope(resolved)) as Box<dyn std::any::Any + Send + Sync>),
        })
    }

    /// Asks iCloud to download the file; returns at once (the folder's
    /// watcher sees it arrive).
    fn request_download(&self, path: &Path) {
        if let Err(error) = NSFileManager::defaultManager().startDownloadingUbiquitousItemAtURL_error(&file_url(path)) {
            tracing::debug!(error = %error.localizedDescription(), "iCloud did not start a download");
        }
    }

    fn coordinate_reading(&self, path: &Path, read: FileOperation<'_>) -> Result<()> {
        coordinate(path, read, |coordinator, url, error, accessor| {
            coordinator.coordinateReadingItemAtURL_options_error_byAccessor(
                url,
                NSFileCoordinatorReadingOptions::empty(),
                Some(error),
                accessor,
            );
        })
    }

    fn coordinate_writing(&self, path: &Path, deleting: bool, write: FileOperation<'_>) -> Result<()> {
        let options = if deleting { NSFileCoordinatorWritingOptions::ForDeleting } else { NSFileCoordinatorWritingOptions::ForReplacing };
        coordinate(path, write, |coordinator, url, error, accessor| {
            coordinator.coordinateWritingItemAtURL_options_error_byAccessor(url, options, Some(error), accessor);
        })
    }
}

/// A started security scope, stopped when dropped.
struct SecurityScope(Retained<NSURL>);

// SAFETY: `NSURL` is immutable, and Apple lists immutable Foundation objects
// as safe to use from any thread; the scope is only ever stopped (once, on
// drop) after it is moved here. objc2 does not mark `NSURL` `Send`/`Sync`
// because a *subclass* could be mutable, and no subclass is involved here.
unsafe impl Send for SecurityScope {}
// SAFETY: as above; nothing reads through a shared reference.
unsafe impl Sync for SecurityScope {}

impl Drop for SecurityScope {
    fn drop(&mut self) {
        // SAFETY: a plain message, balancing the start in `resolve`.
        unsafe { self.0.stopAccessingSecurityScopedResource() };
    }
}

/// Runs `operation` inside an `NSFileCoordinator` accessor, with the URL the
/// coordinator hands out. `start` makes the coordinator call.
fn coordinate(
    path: &Path,
    operation: FileOperation<'_>,
    start: impl FnOnce(&NSFileCoordinator, &NSURL, &mut Option<Retained<objc2_foundation::NSError>>, &block2::DynBlock<dyn Fn(NonNull<NSURL>) + '_>),
) -> Result<()> {
    let url = file_url(path);
    let coordinator = NSFileCoordinator::initWithFilePresenter(NSFileCoordinator::alloc(), None);
    // The accessor is an `Fn` block called at most once; the operation and
    // its outcome go through cells.
    let operation = RefCell::new(operation);
    let outcome: RefCell<Option<Result<()>>> = RefCell::new(None);
    let (operation_ref, outcome_ref) = (&operation, &outcome);
    let accessor = StackBlock::new(move |handed: NonNull<NSURL>| {
        // SAFETY: the coordinator hands a valid URL for the accessor's span.
        let handed_path = path_of(unsafe { handed.as_ref() }).unwrap_or_else(|| path.to_path_buf());
        let result = (operation_ref.borrow_mut())(&handed_path);
        *outcome_ref.borrow_mut() = Some(result);
    });
    let mut error = None;
    start(&coordinator, &url, &mut error, &accessor);
    if let Some(error) = error {
        return Err(JournalStoreError::storage(error.localizedDescription().to_string()));
    }
    outcome.into_inner().unwrap_or_else(|| Err(JournalStoreError::storage("The file could not be coordinated.")))
}

/// A `file:` URL for `path`.
fn file_url(path: &Path) -> Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// The local path a `file:` URL names.
fn path_of(url: &NSURL) -> Option<PathBuf> {
    url.path().map(|path| PathBuf::from(path.to_string()))
}

/// Mints a bookmark for a folder the user has just chosen, so access
/// survives the next launch: what goes into
/// [`FolderReference::bookmark`]. `None` if the system refuses.
pub fn make_bookmark(folder: &Path) -> Option<Vec<u8>> {
    let url = file_url(folder);
    // SAFETY: plain messages; the scope is stopped below if it started.
    let accessing = unsafe { url.startAccessingSecurityScopedResource() };
    let bookmark = url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(CREATION, None, None);
    if accessing {
        // SAFETY: balances the start above.
        unsafe { url.stopAccessingSecurityScopedResource() };
    }
    bookmark.ok().map(|data| data.to_vec())
}
