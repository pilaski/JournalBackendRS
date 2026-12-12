# Status: parked

Work on the Rust port is paused as of 2026-12-12. This note is the place to
start when it resumes: where things stand, what is open, and how to check
that nothing has drifted.

## Where it stands

- **Branch:** `claude/lucid-meitner-bsrokg` in this repository and in
  [JournalBackendKit](https://github.com/pilaski/JournalBackendKit) (its
  README points here). Not merged; no pull request open.
- **Checks at parking time** (Linux, Rust 1.97): `cargo test --workspace`
  110 passed, 0 failed, 1 ignored (the keyring round trip needs a desktop
  credential store); `cargo clippy --workspace --all-targets` and
  `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps` clean;
  `journal-store-apple` clippy-clean for `aarch64-apple-darwin` and
  `aarch64-apple-ios`.
- **What works:** the core, the local-folder and WebDAV backends, the text
  layer and the core of `JournalLibrary` are ported and read and write the
  same files as the Swift package. Platform services come in through small
  crates (keyring, tantivy, Apple). See [FEATURES.md](FEATURES.md) for the
  full comparison and [PORTING.md](PORTING.md) for why things differ.

## Open work, in order

1. **Tests.** 107 Rust tests against 696 in Swift. Port the Swift cases
   area by area (text layer first: it is pure and the Swift tests translate
   directly), then the backends and the library.
2. **Run the Apple crate on a Mac.** `journal-store-apple` has only been
   type-checked. Try bookmark resolution (including a stale bookmark),
   coordinated reads and writes in an iCloud Drive folder, placeholder
   downloads, and Spotlight indexing and search.
3. **Run the Swift suite against shared fixtures.** No Swift toolchain was
   available, so the two sides were never run on the same inputs. A set of
   journal folders both test suites read would catch format drift.
4. **Library gaps that cost performance:** the Spotlight record (Rust
   re-indexes every entry on each refresh; over WebDAV with full text that
   is a request per day) and page digests.
5. **Library features not ported** (largest first): pages and timed entries
   through the library, resources (audit, move, rename), moving and adopting
   journals, sending and copying entries between journals, marks, parking
   a journal with unsent writes, erasing on-device data, the side library,
   folder problem checks. Sharing is tied to the app and may never belong
   here.
6. **Smaller differences** worth revisiting: network reachability, locale-
   aware name ordering, the Keychain accessibility attribute, prefix versus
   substring matching in the tantivy index (all listed in FEATURES.md).

## Resuming

```bash
git fetch origin claude/lucid-meitner-bsrokg
```

```bash
git checkout claude/lucid-meitner-bsrokg
```

```bash
cargo test --workspace
```

```bash
cargo clippy --workspace --all-targets
```

For the Apple crate (needs the targets once: `rustup target add
aarch64-apple-darwin aarch64-apple-ios`):

```bash
cargo clippy -p journal-store-apple --all-targets --target aarch64-apple-darwin
```

Before changing a file format on either side, read PORTING.md: the formats
are shared, so a change to one side needs the same change on the other.
Dependencies were current on 2026-12-10; expect to update `Cargo.lock`
after a long pause (several need Rust 1.88 or newer).
