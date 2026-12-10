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
| `Configuration/SecretStore.swift` (`KeychainSecretStore`) | `journal-store-keyring` |
| `Model/FolderAccess.swift` (`SecurityScopedFolder`), `LocalFolderCoordination.swift` (coordination, downloads) | `journal-store-local-folder/src/access.rs` (the hook), `journal-store-apple/src/folder_access.rs` |
| `Search/CoreSpotlightIndex.swift` | `journal-store-apple/src/spotlight.rs` |
| – (no Swift counterpart: Spotlight answers in-app search there) | `journal-store-tantivy` |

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

## Where the platforms differ

- **Security-scoped bookmarks, file coordination, iCloud downloads.** The
  local-folder backend asks a `FolderAccess` to resolve its folder, to
  coordinate each read and write, and to request a placeholder's download.
  The default (`PlainFolderAccess`) uses paths and plain file I/O, which is
  what the Swift version does off Apple platforms; `journal-store-apple`'s
  `AppleFolderAccess` does what the Swift version does on them (resolve the
  bookmark with the same options, hold the scope while open and stop it on
  the URL it was started on, re-mint a stale bookmark from the bookmarked
  folder, coordinate with `.forReplacing` / `.forDeleting`). One difference:
  Swift names its folder watcher as the coordinator's file presenter, so its
  own writes are not reported back to it; Rust records its own writes
  instead (as it does everywhere), so no presenter is needed.
- **Keychain** → `journal-store-keyring`. On macOS it uses the login keychain
  with the Swift store's service and account, so it finds the same items.
  The Swift store sets `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`;
  the keyring crates do not expose that attribute (the legacy macOS keychain
  has none; on iOS the protected store's default, "after first unlock",
  applies).
- **Core Spotlight** → `journal-store-apple`'s `SpotlightEntryIndex`, a line
  for line port of `CoreSpotlightIndex` (same items, domain, query string).
  Everywhere, `journal-store-tantivy` gives the library a fast in-app index;
  it matches word beginnings (`walk` finds "walking") where Spotlight's query
  matches anywhere in a word.
- **Watching a folder.** Swift uses `NSFilePresenter` / FSEvents on Apple
  platforms and a five-second timer elsewhere. Rust uses `notify`
  (FSEvents, inotify, ReadDirectoryChangesW) to *wake* the same revision
  comparison the timer runs, with a one-minute timer as a safety net; with
  the `watch` feature off, or where events cannot be had, the five-second
  timer. `LocalFolderBackend::look_for_changes` looks at once.
- **Logging.** Swift logs through `os.Logger` (`JournalLog`); Rust through
  `tracing`. Failures that Swift logs and then swallows are logged as
  warnings and swallowed the same way. The app chooses the subscriber
  (`tracing-oslog` reaches the same unified log on Apple platforms).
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
- **Diacritic folding and Finder-like ordering** (`localizedStandardCompare`).
  Folding is NFD decomposition with combining marks dropped. Ordering, by
  default, is an approximation (folded code points, runs of digits by
  value) that agrees with Foundation on ordinary Latin-script names; the
  core's `icu` feature uses the Unicode Collation Algorithm instead (ICU4X,
  CLDR root order, numeric), which is what Foundation builds on. Neither
  follows the user's locale, as Foundation's does: the root order is used.
  The feature is not a separate crate because the ordering is used inside
  the core (sub-pages, folder listings), and a crate could only reach it
  through global state.
- **Concurrency.** The Swift backends and library are actors, which let
  other calls in whenever one awaits. Rust gets the same effect without
  actors: each backend and the library keep their state behind a
  `std::sync::Mutex` that is never held across an `await`, so a slow sync,
  listing or read never holds up a save. Where Swift relies on an actor's
  re-entrancy being harmless, Rust is explicit:
  - a *generation* counter, bumped when a journal is opened or closed, lets
    the outcome of a call that started under the previous journal be
    dropped instead of applied to the new one;
  - opening, switching, removing and closing journals take turns (one async
    lock), so two switches cannot interleave their steps; in Swift the
    actor's turn-taking, together with the generation check, covers this;
  - overlapping `sync` calls are merged: a call that arrives while a sync
    runs waits for it and, if that sync started after it was asked for,
    shares its report, else runs one more;
  - in the WebDAV backend a per-file async lock keeps two sends of one file
    from overlapping.
  Many library getters are plain (non-`async`) functions for the same
  reason: they only read the state.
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
- No Rust WebDAV client crate sends conditional writes (`If-Match`,
  `If-None-Match: *`), which every save relies on to detect conflicts, so
  the client stays in `journal-store-webdav` (on `reqwest` and `quick-xml`).
  Its tests run against `dav-server`, an independent server.
- `journal-store-apple` could only be type-checked here (for
  `aarch64-apple-darwin` and `aarch64-apple-ios`): no Mac was available, so
  bookmark resolution, coordination, downloads and Spotlight have not been
  run. Its `unsafe` blocks are commented with what each relies on; two
  wrappers declare `NSURL` and `CSSearchQuery` handles `Send`, which objc2
  does not, on the grounds given there.
- Several dependencies (keyring stores, `notify`, `tantivy`, ICU4X) need
  Rust 1.88; the core alone still builds with 1.80.
