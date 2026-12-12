# Feature comparison: JournalBackendRS and JournalBackendKit

What the Rust port does compared with the Swift original
([JournalBackendKit](https://github.com/pilaski/JournalBackendKit)), feature
by feature. [PORTING.md](PORTING.md) explains *why* things differ; this file
says *what* differs. Last checked against both codebases on 2026-12-12.

| Mark | Meaning |
| --- | --- |
| ✅ | Same behaviour, same files on disk |
| ≈ | Ported, with a difference noted in the row |
| ➕ | Only in Rust |
| ❌ | Not ported |

## At a glance

| | Swift | Rust |
| --- | --- | --- |
| Source size | 23,300 lines in 3 modules | 15,800 lines in 6 crates |
| Tests | 696 | 107 (1 needs a desktop credential store) |
| Platforms | macOS, iOS, tvOS, watchOS, visionOS; Apple-only parts guarded so the rest builds elsewhere | Linux tested; macOS, iOS and (keyring) Windows type-checked only |
| File formats | – | Byte-compatible: either opens the other's journals |

The core of the two versions is on a par: model, backends, text layer,
sync. The gaps are in the upper layers of `JournalLibrary` (page, resource
and repository management, sending between journals, sharing) and in test
coverage.

## Storage model and backends

| Feature | Swift | Rust | Notes |
| --- | :-: | :-: | --- |
| Entry model (days, ids, revisions, digests) | ✅ | ✅ | |
| Backend trait, capabilities, errors | ✅ | ✅ | Swift's `as?` protocol checks are `as_*()` accessors |
| Backend registry, kinds, settings schema | ✅ | ✅ | |
| Storage providers (one account, several journals) | ✅ | ✅ | |
| Migrating old journals onto providers | ✅ | ✅ | |
| Journal arrangement (days/pages folders, resources) | ✅ | ✅ | |
| `.journal.json` and repository manifest | ✅ | ✅ | Same JSON, byte for byte |
| Swift-compatible JSON (key order, `\/`, 2001 dates) | ✅ | ✅ | |
| **Local folder backend** | ✅ | ✅ | |
| – days, pages, attachments, foreign files | ✅ | ✅ | |
| – revision check on every write (conflicts) | ✅ | ✅ | |
| – atomic writes | ✅ | ✅ | |
| – iCloud placeholders (`.name.icloud`) | ✅ | ≈ | Waited for everywhere; download only requested with `journal-store-apple` |
| – `NSFileCoordinator` | ✅ | ≈ | Only with `journal-store-apple` |
| – security-scoped bookmarks | ✅ | ≈ | Only with `journal-store-apple`; elsewhere the path is used (as in Swift off Apple) |
| – noticing outside changes | ✅ | ≈ | Swift: FSEvents/`NSFilePresenter` on Apple, 5 s timer elsewhere. Rust: `notify` events on all platforms + 1 min safety-net timer |
| **WebDAV backend** | ✅ | ✅ | |
| – conditional writes (`If-Match`, `If-None-Match: *`) | ✅ | ✅ | |
| – offline copy, outbox, pending deletions | ✅ | ✅ | Same on-device layout |
| – merging timed days and journal files | ✅ | ✅ | |
| – clashes kept for the user to resolve | ✅ | ✅ | |
| – sending in the background | ✅ | ✅ | |
| – sync log | ✅ | ✅ | |
| – network reachability (`NWPathMonitor`) | ✅ | ❌ | Rust notices the server is away when a request fails (as Swift does off Apple) |
| HTTP stack | `URLSession`, `XMLParser` | `reqwest` (rustls), `quick-xml` | |

## Text layer

| Feature | Swift | Rust | Notes |
| --- | :-: | :-: | --- |
| Previews (title, excerpt) | ✅ | ✅ | Grapheme-counted, as Swift |
| Tags and tag links | ✅ | ✅ | |
| Entry and journal links, backlinks | ✅ | ✅ | |
| Link context and relinking | ✅ | ✅ | `LinkRelinking` is `LinkContext::relinking` |
| Attachments referenced in text | ✅ | ✅ | |
| Markdown code spans/blocks (left alone) | ✅ | ✅ | |
| Timed notes and timed entries | ✅ | ✅ | |
| Merging timed days | ✅ | ✅ | |
| Sub-pages | ✅ | ✅ | |
| Search snippets | ✅ | ≈ | Offsets are Unicode scalars, not graphemes |
| Case/accent folding | ✅ | ✅ | |
| Finder-like name order (`localizedStandardCompare`) | ✅ | ≈ | Approximation by default; ICU4X collation with the `icu` feature. Neither follows the user's locale |
| `"\r\n"` as one character | ✅ | ≈ | A few line splits on Windows line endings can differ by the `\r` |

## On-device stores

| Feature | Swift | Rust | Notes |
| --- | :-: | :-: | --- |
| Note history (versions, keep, clear) | ✅ | ✅ | |
| Editor drafts | ✅ | ✅ | The store is there; wiring it to an editor is the app's job in both |
| Preview (digest) cache | ✅ | ✅ | |
| Page digests (tags on pages without opening them) | ✅ | ❌ | |
| Spotlight record (index only what changed) | ✅ | ❌ | Rust re-indexes every entry on each refresh: with full text over WebDAV, one request per day |
| Configuration store (journals, providers, active journal) | ✅ | ✅ | JSON files in a folder the app chooses |

## Library (`JournalLibrary`)

| Feature | Swift | Rust | Notes |
| --- | :-: | :-: | --- |
| Restore last journal, fallback on launch | ✅ | ✅ | |
| Add, rename, remove, switch, update journals | ✅ | ✅ | |
| Appearance, pages on/off, providers | ✅ | ✅ | |
| Entries: read, today, by date, save, delete, flush | ✅ | ✅ | |
| Summaries, refresh, fill in missing previews | ✅ | ✅ | |
| Search (index first, then previews) | ✅ | ✅ | |
| Backlinks | ✅ | ✅ | |
| Storing and reading attachments | ✅ | ✅ | |
| Removing, replacing, relinking attachments | ✅ | ❌ | Available on the backends, not through the library |
| Sync, sync state, recent activity, held files | ✅ | ✅ | |
| Resolving conflicts | ✅ | ✅ | |
| Versions (history) | ✅ | ✅ | |
| System index setting and refresh | ✅ | ≈ | Full pass each time (no Spotlight record) |
| Calls running alongside each other | ✅ | ✅ | Swift: actor re-entrancy. Rust: short locks, journal generation check, merged syncs |
| Parking a journal with unsent writes after switching | ✅ | ❌ | Rust flushes on switch; unsent writes wait in the outbox until reopened |
| Pages through the library (`JournalPages`) | ✅ | ❌ | Pages work on the backends (`PageStore`) |
| Timed entries through the library | ✅ | ❌ | The text layer handles them; no library API |
| Day sub-page carry | ✅ | ❌ | |
| Moving a journal or its pages folder | ✅ | ❌ | |
| Adopting a repository's journals and page collections | ✅ | ❌ | Reading the repository manifest is ported |
| Resources: audit, move, rename, counts | ✅ | ❌ | |
| Marks (favourites, pinned) | ✅ | ❌ | |
| Foreign files: append, adopt via the library | ✅ | ❌ | Listing and reading work on the backends |
| Erasing a journal's on-device data | ✅ | ❌ | |
| Side library (reading another journal) | ✅ | ❌ | |
| Sending entries between journals (`EntryDelivery`) | ✅ | ❌ | |
| Copying a journal when its storage changes (`EntryMigration`) | ✅ | ❌ | |
| Waiting changes across journals (`JournalSending`) | ✅ | ❌ | Per backend only |
| Folder problem checks (journal, pages, repository) | ✅ | ❌ | |
| Sharing (inbox, composition, placement, drain) | ✅ | ❌ | Tied to the app's share extension |

## Platform services

| Feature | Swift | Rust | Notes |
| --- | :-: | :-: | --- |
| Passwords in Keychain (macOS, iOS) | ✅ | ≈ | `journal-store-keyring`; same items. Cannot set "after first unlock, this device only" |
| Passwords on Windows (Credential Manager) | ❌ | ➕ | `journal-store-keyring` |
| Passwords on Linux (Secret Service) | ❌ | ➕ | `journal-store-keyring` |
| System search: Spotlight | ✅ | ≈ | `journal-store-apple`; same items and query. Not yet run on a device |
| In-app full-text index on any platform | ❌ | ➕ | `journal-store-tantivy`; matches word beginnings, Spotlight matches anywhere in a word |
| Folder change events off Apple platforms | ❌ | ➕ | `notify` (inotify, ReadDirectoryChangesW) |
| Logging | `os.Logger` | `tracing` | Rust also logs failures Swift swallowed silently |
| Unicode collation option | ❌ | ➕ | `icu` feature |

## Verification

| | Swift | Rust |
| --- | --- | --- |
| Unit and integration tests | 696 | 107 |
| WebDAV tested end to end | no: parser, sync freshness and configuration only | yes, against `dav-server` (an independent WebDAV server): create, read, write, delete, clashes, offline outbox, sync, attachments |
| Apple-only code exercised | not on CI (no Core Spotlight there) | type-checked only (no Mac available) |
| Cross-checked with the other side | – | Rust tests written from the Swift tests and source; the Swift suite was not run (no Swift toolchain here) |

The test gap is the main thing to close before relying on the Rust port:
it covers each area, but with far fewer cases than the Swift suite.
