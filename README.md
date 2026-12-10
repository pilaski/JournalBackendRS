# JournalBackendRS

The storage layer of Simple Markdown Journal, in Rust: plain Markdown files
in a folder or on a WebDAV server, as journals of days, timed notes and pages.

It is a port of the Swift package
[JournalBackendKit](https://github.com/pilaski/JournalBackendKit) and reads
and writes the same files, so a journal can be opened by either. What was
ported, what was left out and why is in [PORTING.md](PORTING.md).

| Crate | What it is |
| --- | --- |
| [`journal-store`](crates/journal-store) | The model, the backend trait, the settings schema, the registry, the text layer (previews, tags, links, timed notes, pages), the on-device stores sync needs, and `JournalLibrary` above them. |
| [`journal-store-local-folder`](crates/journal-store-local-folder) | A backend for a folder on this device (any synced folder). |
| [`journal-store-webdav`](crates/journal-store-webdav) | A backend for a WebDAV server (Nextcloud, ownCloud, …), with a local copy for offline use. |

The backend crates depend on `journal-store`, never the other way round, and
an app registers the kinds it wants:

```rust
use std::sync::Arc;
use journal_store::configuration::{InMemorySecretStore, JsonFileConfigurationStore};
use journal_store::library::{JournalLibrary, LibraryOptions};
use journal_store::BackendRegistry;
use journal_store_local_folder::LocalFolderKind;
use journal_store_webdav::WebDavKind;

async fn open_today() -> journal_store::Result<()> {
    let mut registry = BackendRegistry::new(Arc::new(InMemorySecretStore::default()));
    registry.register(LocalFolderKind::default());
    registry.register(WebDavKind::with_local_directory("/var/lib/my-journal-app"));

    let configuration = Arc::new(JsonFileConfigurationStore::new("/var/lib/my-journal-app/config")?);
    let library = JournalLibrary::new(registry, configuration, LibraryOptions::default());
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

The WebDAV tests run against a small in-process WebDAV server
(`crates/journal-store-webdav/tests/mock_server.rs`); nothing reaches the
network.

```bash
cargo clippy --workspace --all-targets
```

```bash
cargo doc --workspace --no-deps --open
```

Every public item is documented (`#![warn(missing_docs)]` in each crate).

## Platform services the app provides

The Swift package leans on Apple services that have no portable equivalent.
This port defines the seams and leaves the platform side to the app:

- **Passwords** – implement [`SecretStore`] over the platform's credential
  store (Keychain, Windows Credential Manager, Secret Service). Only an
  in-memory store ships here.
- **System search** – implement [`EntryIndex`] to feed the platform's search
  index (Spotlight, Windows Search, Tracker…). `NoEntryIndex` is the default.
- **Where things live** – the app chooses the folders for the WebDAV copy and
  outbox (`WebDavOptions::local_directory`), note history
  (`LibraryOptions::history_directory`) and configuration.

[`SecretStore`]: crates/journal-store/src/configuration/secret_store.rs
[`EntryIndex`]: crates/journal-store/src/search/system_index.rs
