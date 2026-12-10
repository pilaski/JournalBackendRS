# Porting notes

How this Rust workspace corresponds to the Swift package
[JournalBackendKit](https://github.com/pilaski/JournalBackendKit), what was
left out, and where the two necessarily differ. Read this before changing
either side: the file formats are shared, so a change to one usually needs
the same change in the other.

## Correspondence

| Swift (JournalBackendKit) | Rust (JournalBackendRS) |
| --- | --- |
| `JournalStore/Model/*` | `journal-store/src/model/*` |
| `JournalStore/Backend/JournalBackend.swift` (+ capabilities, errors, layout) | `journal-store/src/backend/{journal_backend,capabilities,error,layout}.rs` |
| `Backend/BackendSettings*`, `SettingValue`, `BackendDescriptor`, `StorageProviderMigration` | `backend/{settings,descriptor}.rs` |
| `Backend/BackendRegistry.swift`, `JournalBackendType.swift` | `backend/registry.rs` |
| `Backend/JournalArrangement`, `AttachmentLocation`, `AttachmentStore`, `PageStore`, `ForeignFileStore` | `backend/{arrangement,attachment_location,attachment_store,page_store,foreign_files}.rs` |
| `Backend/JournalSettings`, `RepositoryManifest`, `JournalFile`, `JournalFileMerge` | `backend/{journal_settings,repository_manifest,journal_file,journal_file_merge}.rs` |
| `Backend/LocalMirror`, `PendingWrites`, `PendingDeletions`, `PendingConflicts`, `SyncLog`, `NoteHistory`, `EditorDrafts` | `backend/local_store.rs` |
| `Backend/SyncingStore` & co. | `backend/syncing.rs` |
| `JournalStore/Text/*` | `journal-store/src/text/*` |
| `Search/EntryIndex`, `SpotlightIndexing`, `SearchSnippet` | `search/{system_index,search_snippet}.rs` (`SpotlightIndexing` → `SystemIndexing`) |
| `Configuration/*` | `journal-store/src/configuration/*` |
| `JournalLibrary.swift` (core) | `journal-store/src/library.rs` |
| `JournalStoreLocalFolder/*` | `journal-store-local-folder/src/*` |
| `JournalStoreWebDAV/*` | `journal-store-webdav/src/*` |

Swift protocol conformances that the code discovers with `as?` (`backend as?
any PageStore`) are `as_page_store()`, `as_attachment_store()`,
`as_syncing_store()` … on `JournalBackend`, returning `None` by default.

## Not ported yet

These parts of the Swift package have no Rust counterpart. Everything they
build on is here, so each can be added without changing what exists.

- **The rest of `JournalLibrary`** – moving a journal or its pages folder
  within a repository, adopting a repository's journals and page
  collections, relocating / renaming / auditing resources (`AssetAudit`,
  `AssetLinkCache`), document marks (favourites, pinned), erasing a
  journal's data, appending to and adopting foreign files through the
  library, and the side library used to read another journal.
- **Library extensions** – `JournalPages` (pages through the library, page
  digests), `JournalTimedEntries`, `DaySubpageCarry`, `EntryDelivery`
  (sending entries between journals), `EntryMigration` (copying a journal
  when its storage changes), `JournalSending` (waiting changes across
  journals).
- **Parking** – the Swift library keeps a journal that still has writes
  to send open in the background after switching away from it. Here,
  switching closes the previous journal, and closing flushes it; writes the
  server did not take stay in the outbox and go out the next time that
  journal is opened.
- **Sharing** (`Sharing/*`: the share inbox, composition, placement and
  drain). It is tied to the app's share extension.
- **Logging** – Swift logs through `os.Logger` (`JournalLog`). The Rust
  crates do not log; failures that Swift logs and then swallows are
  swallowed silently.

## Where the platforms differ

- **Security-scoped bookmarks** (`FolderAccess.swift`). A `FolderReference`
  keeps its bookmark data so the JSON round-trips, but the Rust side never
  resolves it: it uses the folder's path. On Apple platforms an app using
  this port has to resolve bookmarks itself.
- **Keychain** → `SecretStore`, with only an in-memory implementation here.
- **Core Spotlight** → `EntryIndex`; no index ships (`NoEntryIndex`).
- **File coordination and iCloud.** The Swift local-folder backend uses
  `NSFileCoordinator` and asks iCloud to download placeholders. Here files
  are read and written directly (writes are still atomic: temporary file and
  rename), and an iCloud placeholder (`.name.icloud`) is waited for (up to
  ten seconds) but never requested.
- **Watching a folder.** Swift uses `NSFilePresenter` / FSEvents on Apple
  platforms and a timer elsewhere; Rust always uses the timer (every five
  seconds, `LocalFolderBackend::look_for_changes` to look at once).
- **Network reachability** (`NWPathMonitor`) is not ported: the WebDAV
  backend finds out the server is away when a request fails, as Swift does
  off Apple platforms.
- **Where on-device data lives.** Swift puts the WebDAV copy, outbox and
  note history in Application Support. Here the app passes the directories
  in (`WebDavOptions::local_directory`, `LibraryOptions::history_directory`);
  below them the layout is Swift's (`LocalMirror/<id>/`, `PendingWrites/<id>/`
  …).
- **HTTP.** `URLSession` → `reqwest` with rustls; `XMLParser` →
  `quick-xml`. Timeouts are 30 s to connect and 60 s between reads.

## Where the languages differ

- **Characters.** Swift's `String.count` counts grapheme clusters; the Rust
  text layer counts graphemes too (`unicode-segmentation`) wherever a count
  is visible (title and excerpt lengths). Scanning for Markdown markers is
  done on bytes, which is safe because every marker is ASCII. One visible
  difference: Swift treats `"\r\n"` as a single character, so a few line
  splits on Windows line endings can differ by the `\r`.
- **Search snippet offsets** are Unicode scalar offsets, not grapheme
  offsets.
- **Diacritic folding and Finder-like ordering** (`localizedStandardCompare`)
  are approximations: NFD decomposition with combining marks dropped, and a
  case-insensitive comparison that orders runs of digits by value. They agree
  with Foundation on ordinary names, not on every locale's rules.
- **Concurrency.** The Swift backends and library are actors. Here each
  backend keeps its state behind a `std::sync::Mutex` that is never held
  across an `await`, with a per-file async lock so two sends of one file
  never overlap; the library holds an async lock for the whole of each call.
  The library therefore does not re-enter itself the way an actor can: a
  long sync holds other library calls until it ends.
- **Revisions of local files** are `"<modification time>-<size>"`, as in
  Swift, but the time is formatted by Rust's float printing; the strings are
  only ever compared on one device, so this never crosses platforms.

## Difficulties met while porting

- No Swift toolchain was available, so the Swift tests could not be run
  against the same inputs. The Rust tests were written from the Swift tests
  and source instead; where a test of mine disagreed with the Swift source,
  the Swift source was taken as right.
- The local stores (mirror, outbox, conflicts, log, history) first shared one
  folder per journal; the WebDAV tests caught them reading each other's
  files, and each now has its own folder, as in Swift.
- `JournalLibrary` is about 3,900 lines of Swift with another 2,500 in
  extensions; porting it whole was out of scope for this pass, hence the
  list above.
