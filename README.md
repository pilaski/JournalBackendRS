# JournalBackendRS

The storage layer of Simple Markdown Journal, in Rust: plain Markdown files
in a folder or on a WebDAV server, as journals of days, timed notes and pages.

It is a port of the Swift package
[JournalBackendKit](https://github.com/pilaski/JournalBackendKit) and reads
and writes the same files, so a journal can be opened by either. What was
ported, what was left out and why is in [PORTING.md](PORTING.md); a
feature-by-feature comparison is in [FEATURES.md](FEATURES.md).

**Status: parked** (2026-12-12). Where it stands, the open work in order and
how to resume are in [STATUS.md](STATUS.md).

| Crate | What it is |
| --- | --- |
| [`journal-store`](crates/journal-store) | The model, the backend trait, the settings schema, the registry, the text layer (previews, tags, links, timed notes, pages), the on-device stores sync needs, and `JournalLibrary` above them. |
| [`journal-store-local-folder`](crates/journal-store-local-folder) | A backend for a folder on this device (any synced folder). |
| [`journal-store-webdav`](crates/journal-store-webdav) | A backend for a WebDAV server (Nextcloud, ownCloud, …), with a local copy for offline use. |
| [`journal-store-keyring`](crates/journal-store-keyring) | Passwords in the platform's credential store: Keychain (the same items as the Swift app), Windows Credential Manager, Secret Service. |
| [`journal-store-tantivy`](crates/journal-store-tantivy) | A full-text search index for in-app search, on every platform. |
| [`journal-store-apple`](crates/journal-store-apple) | Apple only: security-scoped bookmarks, `NSFileCoordinator`, iCloud downloads and Spotlight. Empty elsewhere. |

Everything depends on `journal-store`, never the other way round, and the
core pulls in no platform API: what a platform offers comes in through the
small crates above. An app registers the kinds it wants:

```rust
use std::sync::Arc;
use journal_store::configuration::JsonFileConfigurationStore;
use journal_store::library::{JournalLibrary, LibraryOptions};
use journal_store::BackendRegistry;
use journal_store_keyring::KeyringSecretStore;
use journal_store_local_folder::LocalFolderKind;
use journal_store_tantivy::TantivyEntryIndex;
use journal_store_webdav::WebDavKind;

async fn open_today() -> journal_store::Result<()> {
    let secrets = KeyringSecretStore::native("com.example.Journal.backend")?;
    let mut registry = BackendRegistry::new(Arc::new(secrets));
    registry.register(LocalFolderKind::default());
    registry.register(WebDavKind::with_local_directory("/var/lib/my-journal-app"));

    let configuration = Arc::new(JsonFileConfigurationStore::new("/var/lib/my-journal-app/config")?);
    let options = LibraryOptions {
        index: Arc::new(TantivyEntryIndex::open("/var/lib/my-journal-app/SearchIndex")?),
        ..LibraryOptions::default()
    };
    let library = JournalLibrary::new(registry, configuration, options);
    if library.restore().await? {
        let today = library.entry_for_today().await?;
        println!("{}", today.text);
    }
    Ok(())
}
```

## Journals on disk

A journal is a folder of Markdown files, one per day, named by date
(`2026-09-09.md`). Pages are other Markdown files beside them (or in a pages
folder); pictures and other resources go in a subfolder (`attachments` or, for
new journals, `resources`) or beside the note. A `.journal.json` in the
journal's folder carries its name, icon, colour and arrangement, so another
device opening it sees the same journal. All of this is byte-compatible with
the Swift package, including the JSON (key order, spacing, `\/` escapes,
dates as seconds since 2001-01-01).

## Building and testing

```bash
cargo test --workspace
```

The WebDAV tests run against a real WebDAV server, the `dav-server` crate
serving a temporary folder on a local port
(`crates/journal-store-webdav/tests/dav_server/mod.rs`); nothing reaches the
network. The keyring tests use `keyring-core`'s mock store; one ignored test
(`cargo test -p journal-store-keyring -- --ignored`) round-trips through the
real credential store on a desktop.

The Apple crate cannot run on Linux. Check that it still compiles with:

```bash
rustup target add aarch64-apple-darwin aarch64-apple-ios
```

```bash
cargo clippy -p journal-store-apple --all-targets --target aarch64-apple-darwin
```

```bash
cargo clippy --workspace --all-targets
```

```bash
cargo doc --workspace --no-deps --open
```

Every public item is documented (`#![warn(missing_docs)]` in each crate).

## Platform services

The Swift package leans on Apple frameworks. The core defines a seam for
each, and a small crate fills it:

| Service | Seam | Implementations |
| --- | --- | --- |
| Passwords | [`SecretStore`] | `journal-store-keyring` (all desktop and Apple platforms); `InMemorySecretStore` |
| Search index | [`EntryIndex`] | `journal-store-tantivy` (in-app, everywhere); `journal-store-apple`'s `SpotlightEntryIndex` (system search on Apple platforms); `NoEntryIndex` (default) |
| Getting at a folder | [`FolderAccess`] | `PlainFolderAccess` (default); `journal-store-apple`'s `AppleFolderAccess` (bookmarks, file coordination, iCloud downloads) |
| Noticing changes to a folder | built in | file-system events through `notify` (default `watch` feature), with a timer as a safety net or fallback |
| Logging | `tracing` | the app installs a subscriber (`tracing-subscriber`, or `tracing-oslog` to reach Apple's unified log) |

The app still chooses where its own data lives: the folders for the WebDAV
copy and outbox (`WebDavOptions::local_directory`), note history
(`LibraryOptions::history_directory`), the search index and configuration
(the `directories` crate gives each platform's conventional places).

### Cargo features

| Crate | Feature | Default | What it does |
| --- | --- | --- | --- |
| `journal-store` | `icu` | off | Orders names with ICU4X collation (CLDR root order, numbers by value) instead of the built-in approximation of `localizedStandardCompare`. |
| `journal-store-local-folder` | `watch` | on | Wakes on file-system events instead of only looking every five seconds. |
| `journal-store-keyring` | `native` | on | The platform credential stores; without it, only `KeyringSecretStore::with_store`. |

The core builds with Rust 1.80. The keyring, tantivy and local-folder (with
`watch`) crates, and the core with `icu`, need Rust 1.88, as their
dependencies do.

[`SecretStore`]: crates/journal-store/src/configuration/secret_store.rs
[`EntryIndex`]: crates/journal-store/src/search/system_index.rs
[`FolderAccess`]: crates/journal-store-local-folder/src/access.rs
