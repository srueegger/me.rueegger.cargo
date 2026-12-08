# Technical Documentation — Cargo

## Project Overview

- **App ID:** `me.rueegger.cargo`
- **Binary:** `cargo-app`
- **Display Name:** Cargo
- **Language:** Rust
- **GUI Framework:** GTK 4.24 + libadwaita 1.10
- **Build System:** Meson + Cargo
- **Distribution:** Flatpak (GNOME 51 Runtime, x86_64 and aarch64)
- **License:** GPL-2.0-only

## Architecture

### Workspace: Core and GNOME App

The Rust code is a Cargo workspace with two packages:

- **`cargo-core`** (`core/`): toolkit-independent library, no GTK, GLib,
  libsecret or gettext. It holds everything a second frontend (e.g. a native
  macOS app) would reuse:
  - `protocol/`: FTP, FTPS, SFTP behind the `Protocol` trait, plus the
    integration tests
  - `connection.rs`: `ConnectionHandle`, runs protocol calls on a shared
    tokio runtime and returns results via `async-channel` (`Send + Sync`)
  - `sites.rs`: `SiteProfile` / `SiteStore` (`sites.json`); the default
    location comes from `dirs::data_dir()`, which matches GLib's
    `user_data_dir()` on Linux and inside the Flatpak
  - `transfer/`: the transfer queue (`TransferQueue`, one per connection),
    expanding selected folders into single-file transfers (`expand`) and
    the decisions for existing destinations (`ConflictAction`,
    `should_transfer`, rename scheme)
  - `edit.rs`: editing remote files (`EditSessions`, see [Editing Remote
    Files](#editing-remote-files))
  - `local.rs`: reading local directories in the same shape as remote ones
  - `format.rs`: human-readable sizes
- **`cargo-app`** (repo root, `src/`): the GNOME app. UI, dialogs, the
  keyring (libsecret) and gettext stay here. `src/transfer/queue.rs`
  mirrors the core queue into a `gio::ListStore` of GObject items.

CI and `scripts/vm-test.sh` fail if `cargo-core` gains a dependency on a
GNOME library. Both packages share the workspace version.

### Native macOS App

Besides the GNOME app there is a SwiftUI app for macOS (arm64, macOS 15+):

- **`ffi/`** (`cargo-ffi`): UniFFI wrapper around `cargo-core`. It builds as
  a static library (`libcargo_ffi.a`); `uniffi-bindgen` generates the Swift
  bindings and the module map into `macos/Generated/` (git-ignored).
- **`macos/`**: the app. `project.yml` (XcodeGen) generates
  `Cargo.xcodeproj` (git-ignored). A pre-build script calls
  `scripts/mac-build-core.sh $CONFIGURATION`, which builds the FFI crate for
  `aarch64-apple-darwin` and regenerates the bindings. Sources are in
  `macos/Cargo/` (`App`, `Files`, `Operations`, `Sites`, `Transfers`,
  `Resources`), unit tests in `macos/CargoTests/`. Passwords are kept in the
  macOS keychain.
- The macOS app is built on the host, not in the VM.

```bash
scripts/mac-setup.sh               # one-time: rustup, xcodegen, aarch64-apple-darwin target
scripts/mac-build-core.sh [debug|release]   # core + Swift bindings
scripts/mac-build.sh               # release build, ad-hoc signature, dist/Cargo-<X.Y>-macos-arm64.zip
cd macos && xcodegen && TEST_RUNNER_CARGO_SKIP_KEYCHAIN_TESTS=1 \
  xcodebuild test -scheme Cargo -destination 'platform=macOS,arch=arm64' -derivedDataPath build
```

`CARGO_SKIP_KEYCHAIN_TESTS=1` skips the tests that need a login keychain
(CI runners have none). `xcodebuild` forwards only variables with the
`TEST_RUNNER_` prefix to the test process, hence the prefix.

The ZIP is signed ad-hoc (`codesign -s -`): there is no Developer ID and no
notarization, so Gatekeeper blocks the first launch (System Settings →
Privacy & Security → Open Anyway, or
`xattr -dr com.apple.quarantine /Applications/Cargo.app`). The About panel
shows `CFBundleShortVersionString`, which must stay `MAJOR.MINOR`.

### Transfer Queue

`cargo_core::transfer::TransferQueue` runs transfers one after another on
the core's tokio runtime. Frontends plug in two traits:

- `TransferObserver`: `item_added`, `status_changed`, `progress`,
  `queue_drained` (with a `QueueSummary` for the notification). Called on a
  tokio thread; the GTK app forwards the events over an `async-channel` to
  the main loop.
- `ConflictResolver`: asked when a destination exists; `None` (dialog
  closed) skips. An answer with "apply to queue" holds until the queue is
  drained.

Transfers run over their own connection, which opens with the first
transfer and closes after 60 s idle, so the file lists stay usable. Each
transfer can be paused, resumed, cancelled and retried (also all at once);
resuming continues at the partial file's size (FTP via REST/APPE, SFTP via
offset). Cancelling deletes the partial file the transfer wrote: one it
created, and also a file that existed before and was being overwritten
(already damaged); then the item reports `Cancelled` with the note
`OVERWRITTEN_FILE_REMOVED` and both frontends say so. A file the transfer
continued (conflict answer Resume) or never wrote to stays. Paused items
are not cancelled when quitting: like failed and cancelled ones they are
removed and keep their partial files (`discard_inactive`, then
`cancel_running`). The running transfer reports speed and remaining time
(`core/src/transfer/queue.rs`).

The GTK app reloads the destination panel after each completed or failed
transfer. Remote listings carry a load generation so that only the newest
of several overlapping reloads fills the list.

### Editing Remote Files

"Edit" on a server file opens it in the system's default app and uploads it
again when it is saved. The rules live in `core/src/edit.rs`
(`EditSessions`, one per window/app), the apps only open the editor, watch
the files and show the dialogs.

- **Session**: `EditSessions::open` downloads the file over the connection's
  queue (`enqueue_front`) into a folder of its own, `<cache>/<session>/<name>`
  (the editor sees the file name). Cache roots: GNOME
  `glib::user_cache_dir()/cargo/edit` (Flatpak:
  `~/.var/app/me.rueegger.cargo/cache`), macOS
  `FileManager.temporaryDirectory/Cargo-Edit`. Opening the same server file
  again reuses the session. Sessions do not survive a restart; the cache
  folder of a session is removed when it ends and on quit.
- **Watching** (apps): a `gio::FileMonitor` (GNOME) or a `DispatchSource`
  (macOS) on the session *folder*, not the file, so editors that save via
  rename are noticed. Events are debounced: after 1 s without a further
  event the app calls `EditSessions::file_changed`.
- **Decision** (core): the content hash is compared with the last download
  or upload; equal means nothing happens. Otherwise Cargo asks
  (`EditPrompter::ask_upload`) unless "Für diese Datei nicht mehr fragen"
  was ticked, then uploads. A save during a running upload queues exactly
  one more round.
- **Foreign changes**: every upload is a `TransferRequest` with
  `overwrite: Some(Overwrite::IfUnchanged { size, modified })` taken from the
  server listing at download/upload time. The queue worker checks this
  right before the upload (not when enqueuing); if size or time differ, or
  the file is gone, the item is skipped with the note `REMOTE_CHANGED` and
  the core asks `EditPrompter::ask_overwrite_changed`, also for files marked
  "do not ask again". Only "Überschreiben" enqueues again with
  `Overwrite::Always`. Both variants skip the conflict resolver. Plain
  transfers use `overwrite: None`.
- **FTP limitation**: FTP `LIST` often reports modification times only to
  the minute, so a foreign change with the same size within the same minute
  goes unnoticed. SFTP is not affected.
- **Observers**: `EditObserver` (session added/changed/removed, `open_file`)
  and `EditPrompter` (the questions). The queue's events reach the core
  through `EditSessions::queue_observer(inner)`, which wraps the frontend's
  `TransferObserver`; its callbacks only push into a channel because they
  run under the queue's lock.
- **Disconnect and quit**: sessions with unsent changes ask "Hochladen",
  "Verwerfen" or "Abbrechen" before disconnecting; uploads continue on a
  detached queue. `holds_queue(queue)` tells the frontend to keep that queue
  (and its connection) alive until no session needs it. On quit, unsent
  changes are listed and only "Verwerfen und beenden" or "Abbrechen" is
  offered; nothing is uploaded.
- **UI**: the "Edited Files" section above the transfer queue (state, Upload
  and Close buttons).

### SFTP Host Keys

`core/src/host_keys.rs` checks SFTP server keys (trust on first use).
Cargo's own file is `dirs::data_dir()/cargo/known_hosts`; `~/.ssh/known_hosts`
is only read. An unknown key asks the frontend for confirmation with its
fingerprint, a changed key is a clear warning, and keys marked `@revoked`
are refused.

### Build System

The project uses Meson as the primary build system, which delegates to Cargo for Rust compilation.

- `meson.build` (root): Project definition, dependency checks, subdirectories
- `src/meson.build`: Invokes `cargo build` with appropriate profile flags
- `data/meson.build`: Processes desktop files, metainfo, GSchema, GResources
- `build.rs`: Compiles GResources before Rust compilation

### Environment Variables (Build Time)

These are set by Meson and consumed by `src/config.rs` via `env!()`:

- `APP_ID`: Application identifier (`me.rueegger.cargo`)
- `GETTEXT_PACKAGE`: Gettext domain (`cargo-app`)
- `LOCALEDIR`: Path to locale files
- `PKGDATADIR`: Path to installed data files

### GObject Subclassing Pattern

All GTK widgets use the standard gtk-rs subclassing pattern:

1. Inner `mod imp` with `#[glib::object_subclass]`
2. `glib::wrapper!` macro for the public type
3. `CompositeTemplate` for UI-bound widgets

### Context Menus (PopoverMenu)

When adding a `PopoverMenu` via `set_parent()` on a widget (e.g. `ColumnView`), you **must**:

1. Store the `PopoverMenu` in the parent widget's `imp` struct (e.g. `RefCell<Option<gtk::PopoverMenu>>`)
2. Call `popover.unparent()` in the `dispose()` method of the parent widget

Without this, GTK will emit warnings on shutdown:
`Finalizing GtkColumnView, but it still has children left: GtkPopoverMenu`

See `CargoWindow` for the reference implementation.

### Async Model

- **Tokio Runtime**: Static runtime for network I/O (suppaftp, russh), owned by `cargo-core`
- **async-channel**: Communication from Tokio threads to GTK main thread
- **glib::spawn_future_local**: UI-safe async operations on the GTK main loop
- GTK widgets are NEVER accessed from Tokio threads

### Password Storage (Keyring)

Passwords are stored securely in the system keyring via `libsecret` (GNOME Keyring / Secret Service API).

- **Schema**: `me.rueegger.cargo.Password` with a `site-id` attribute
- **Storage**: Passwords are stored/retrieved per site profile ID
- **Site Manager**: Password field is auto-populated from keyring when selecting a site
- **Sidebar Connect**: If a password exists in the keyring, connects directly without prompting
- **Deletion**: Passwords are removed from the keyring when a site is deleted
- **Flatpak**: Requires `--talk-name=org.freedesktop.secrets` in finish-args

Passwords are never written to `sites.json` on disk.

### Protocol Abstraction

New protocols can be added by implementing the `Protocol` trait:

```rust
#[async_trait]
pub trait Protocol: Send + Sync {
    async fn connect(&mut self, config: &ConnectionConfig) -> Result<()>;
    async fn disconnect(&mut self) -> Result<()>;
    async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>>;
    // ... additional methods
}
```

## Development

Nothing is built on the macOS host: there is no Rust, Meson or flatpak-builder
there. Builds run in the Multipass VM `cargo-dev` (Ubuntu 26.10, GNOME 51:
GTK 4.24, libadwaita 1.10). Thin wrapper scripts in `scripts/` run the
commands inside the VM:

```bash
scripts/vm-setup.sh                # one-time: create the VM, mount the repo, install the toolchain
scripts/vm-build.sh                # meson compile (debug), build dir ~/build inside the VM
scripts/vm-build.sh release        # meson compile (release), build dir ~/build-release inside the VM
scripts/vm-test.sh                 # cargo test + meson test + metainfo validation
scripts/vm-sources.sh              # regenerate cargo-sources.json from Cargo.lock
scripts/vm-protocol-test.sh        # FTP/FTPS/SFTP integration tests against local servers
scripts/vm-flatpak.sh              # local flatpak-builder test build (state in ~/flatpak inside the VM)
scripts/vm-update.sh               # apt full-upgrade inside the VM
scripts/vm-enter.sh                # interactive shell inside the VM
```

- The repo is mounted at `/home/ubuntu/cargo`. Build directories must stay
  outside the mount; `sed -i` and other rename-based tools fail on it.
- The VM has no graphical session. For a UI check run the app under
  `dbus-run-session -- xvfb-run -a` and take a screenshot.
- On Apple Silicon the VM is `aarch64`: Flatpaks built there are ARM-only
  test builds. Published builds come from GitHub Actions (see below).
- Create the VM with `multipass launch` first and mount afterwards
  (`vm-setup.sh` does this): `multipass launch --mount` crashed multipassd
  on macOS.

### Prerequisites (for builds outside the VM)

- Rust stable toolchain
- Meson >= 1.1
- GTK4 development libraries >= 4.24
- libadwaita development libraries >= 1.10
- libsecret development libraries >= 0.20
- gettext tools

### cargo-sources.json

The Flatpak builds offline from `cargo-sources.json`, which lists every crate
in `Cargo.lock`. The file is committed. After every change to `Cargo.lock`:

```bash
scripts/vm-sources.sh
```

`flatpak-cargo-generator.py` is a copy of
[flatpak-builder-tools](https://github.com/flatpak/flatpak-builder-tools)
(`cargo/`); it needs `python3-aiohttp` and `python3-tomlkit` (installed in
the VM).

### Protocol integration tests

`core/src/protocol/tests.rs` exercises the whole `Protocol` trait (connect,
list, mkdir, upload with progress, download, rename, chmod, delete) for FTP,
FTPS and SFTP (password and key file), plus rejection of a wrong password.
The tests are `#[ignore]`d by default. `scripts/vm-protocol-test.sh` sets up
vsftpd (with a throwaway test CA for FTPS) and OpenSSH in the VM and runs
them. Run it after every update of `suppaftp`, `russh` or `russh-sftp`.

### Versioning

Cargo follows the GNOME version scheme (since 51.0, before that 0.x):

- **MAJOR.MINOR**, e.g. 51.0, 51.1, 51.2
- MAJOR: GNOME runtime (51 = GNOME 51)
- MINOR: releases within that GNOME cycle
- `Cargo.toml` needs three components and carries `MAJOR.MINOR.0`; the
  About dialog shows `MAJOR.MINOR`.

### Releasing

Use the release script to bump the version across all files (runs on the
macOS host, only needs `python3`):

```bash
./scripts/release.sh <version> "<changelog description>"
```

Example:
```bash
./scripts/release.sh 51.1 "Fix sorting in the transfer queue"
```

The script updates: `Cargo.toml`, `Cargo.lock`, `meson.build`, `po/en.po`,
`po/de.po`, `macos/project.yml` (`MARKETING_VERSION` = X.Y,
`CURRENT_PROJECT_VERSION` + 1), and adds a new `<release>` entry to
`data/me.rueegger.cargo.metainfo.xml.in` with today's date. Review changes
with `git diff` before committing.

Full release flow:

1. `./scripts/release.sh X.Y "..."` on a `release-X.Y` branch
2. If dependencies changed: `scripts/vm-sources.sh`
3. `scripts/vm-test.sh`, `scripts/vm-protocol-test.sh` and `scripts/vm-flatpak.sh`
4. Commit, push, open a pull request; CI must be green
5. Merge to `main`, then tag and push: `git tag -a vX.Y -m "Release version X.Y" && git push origin vX.Y`
6. Approve the `flatpak-publish` deployment on the workflow run
7. The `release-assets` job has already created a draft GitHub release for
   the tag (notes from the newest `<release>` in the metainfo) and attached
   the macOS ZIP and both Linux tarballs; review and publish it

### Publishing (GitHub Actions)

`.github/workflows/flatpak.yml` (same setup as Boot Mate):

- **Every push to `main`/`release-*` and every pull request:** tests in an
  Ubuntu 26.10 container, Flatpak builds for x86_64 and aarch64 in the
  `gnome-51` image of flathub-infra. The OSTree build repositories are kept
  as artifacts for 14 days.
- **Tags `v*`, or a manual run with "publish" ticked:** additionally fetch
  the current repository from the server, import and sign both builds,
  update the metadata and upload to https://flatpak.rueegger.dev.

- **The `macos` job** (`macos-26`, newest installed Xcode for Swift 6.2, every push and pull request): installs
  xcodegen, runs the macOS tests, builds the ZIP with `scripts/mac-build.sh`
  and keeps it as artifact `macos-arm64` for 14 days. It has no
  `contents: write`.
- **The `release-assets` job** (tags `v*` only, after `test`, `build` and
  `macos`): creates the draft release `vX.Y` (if missing) and uploads the
  macOS ZIP and the two Linux tarballs with `gh release upload --clobber`.
  It is the only job with `contents: write`, and it needs no secrets.

### Linux tarballs (FlatPark)

The `build` job also packs `Cargo-<version>-linux-<arch>.tar.xz` (x86_64
and aarch64) from the Flatpak build and keeps it as artifact
`linux-<arch>`. It holds `cargo/bin/cargo-app`, the translations
(`cargo/share/locale/*/LC_MESSAGES/cargo-app.mo`), the compiled settings
schema (`cargo/share/glib-2.0/schemas/gschemas.compiled`) and the licence
(`cargo/share/doc/cargo/COPYING`). The FlatPark package in
`packaging/flatpark/me.rueegger.cargo/` installs it as extra data under
`/app/extra` and starts it through `cargo-app-wrapper`, which sets
`CARGO_LOCALEDIR` and `GSETTINGS_SCHEMA_DIR` to that tree.
`CARGO_LOCALEDIR` (`src/main.rs`) overrides where Cargo looks for its
translations; without it Cargo uses the first existing directory of the
build-time `LOCALEDIR`, `PKGDATADIR/locale` and `/app/share/locale`.

The publish job runs in the GitHub environment `flatpak-publish` (required
reviewer) and needs these secrets there:

| Secret | Content |
|--------|---------|
| `FLATPAK_GPG_PRIVATE_KEY_B64` | Signing key `A597D880A0505622AA55A6CB0718DBE47E8CA409`, exported and base64-encoded |
| `FLATPAK_GPG_PASSPHRASE` | Passphrase of the signing key (if any) |
| `DEPLOY_SSH_KEY` | Private SSH key allowed on `scifitre@rueegger.dev` |
| `DEPLOY_KNOWN_HOSTS` | `ssh-keyscan -t ed25519 rueegger.dev` |

The server holds the only complete copy of the repository (it also contains
Boot Mate), so every publish starts from its current state. The old
`~/Sites/flatpak.rueegger.dev/publish.sh` builds from a local repository
copy and would delete builds uploaded by CI; do not use it unchanged.

## GitHub Pages

The project has a product landing page served via GitHub Pages from the `docs/` directory on `main`.

- **URL:** https://srueegger.github.io/me.rueegger.cargo/
- **Source:** `docs/index.html` (single-file, no build step)
- **Screenshots:** `docs/screenshots/`, named `<linux|macos>-<view>-<light|dark>.png`; README, website and metainfo all use this folder
- **Favicon:** `docs/favicon.svg` (copy of app icon)
- **Languages:** Automatic detection (DE/EN) via JavaScript, same approach as flatpak.rueegger.dev
- **Platforms:** a Linux/macOS switch (detected from the browser, choice kept in `localStorage`) swaps screenshots, feature cards and install steps; elements carry `data-platform`
- **Screenshots on the page:** each is a light/dark slider (`.compare`, a range input over two stacked images)

Linux screenshots: `scripts/vm-screenshots.sh` (debug build and test servers in the VM). It takes the overview, conflict, Site Manager and edit views; `vm-shoot.sh edit` inside the VM retakes only the edit view (`linux-edit-*`). The VM opens "Edit" in a terminal vim, which the script closes; the saves are simulated by appending to the local copies in the cache. macOS screenshots: `scripts/mac-screenshots.sh prepare|launch|shot|clean`; the clicks in between are manual. The edit view (`macos-edit-*`) uses `robots.txt` and `todo.txt` from the demo data, opened in TextEdit. `shot` needs Screen Recording permission for the calling process; without it, capture the window region with another tool and scale it to the size of the other macOS screenshots (1394×868).

## i18n / Translations

**Every user-visible string must be translatable.** This is a hard requirement.

- Primary language: English (EN)
- Translations: German (DE)
- DE_AT and DE_CH fall back to `de.po` via standard gettext behavior
- `.po` files are in `po/`, listed in `LINGUAS`
- `POTFILES` lists all files containing translatable strings

### Rules for new code

1. **UI files (`.ui`)**: Every user-visible string must have `translatable="yes"`
2. **Rust source**: Wrap all user-visible strings with `gettext()` from `gettextrs`
   - Simple strings: `gettext("Disconnect")`
   - Format strings: `gettext("Error: %s").replace("%s", &value)` (use `%s` placeholder)
   - Plurals: `ngettext("%u item", "%u items", n).replace("%u", &n.to_string())`
3. **Desktop/metainfo files**: Handled automatically by `i18n.merge_file()` in meson
4. **POTFILES**: Add any new source file that contains `gettext()` calls
5. **Both `.po` files**: Add `msgid`/`msgstr` entries for every new string in `de.po` and `en.po`

### What NOT to translate

- Log messages (`log::error!`, `log::warn!`, etc.)
- Technical identifiers (icon names, CSS classes, GSettings keys)
- Library names in credits (proper nouns)

## Git Workflow

- Each feature is developed on its own branch
- Branches are merged to `main` and then deleted
- Commit messages are in English, conventional style
- No references to AI tools in commits

## File Structure

```
me.rueegger.cargo/
├── Cargo.toml              # Workspace + GNOME app package (cargo-app)
├── core/                   # cargo-core: toolkit-independent library
│   ├── Cargo.toml
│   └── src/
│       ├── lib.rs
│       ├── connection.rs   # ConnectionHandle (tokio ↔ frontend bridge)
│       ├── sites.rs        # Site profile persistence (sites.json)
│       ├── format.rs       # format_size
│       ├── local.rs        # Local directory listing
│       ├── edit.rs         # Edit sessions for remote files
│       ├── transfer/       # Queue, folder expansion, conflict decisions
│       └── protocol/       # Protocol trait, FTP/FTPS, SFTP, integration tests
├── build.rs                # GResource compilation
├── meson.build             # Root Meson config
├── meson.options           # Build profile option
├── me.rueegger.cargo.yml   # Flatpak manifest
├── cargo-sources.json      # Offline crate sources for the Flatpak (generated)
├── flatpak-cargo-generator.py
├── .github/workflows/flatpak.yml  # CI: tests, Flatpak builds, publishing
├── ffi/                    # cargo-ffi: UniFFI bindings of the core for Swift
├── macos/                  # Native macOS app (SwiftUI, XcodeGen project.yml)
├── scripts/
│   ├── release.sh          # Version bump (incl. macos/project.yml)
│   ├── mac-*.sh            # macOS app: toolchain, core build, release ZIP
│   └── vm-*.sh             # Multipass build environment (macOS)
├── data/
│   ├── meson.build
│   ├── cargo-app.gresource.xml
│   ├── style.css           # Application stylesheet
│   ├── me.rueegger.cargo.desktop.in
│   ├── me.rueegger.cargo.metainfo.xml.in
│   ├── me.rueegger.cargo.gschema.xml
│   ├── me.rueegger.cargo.service.in
│   ├── icons/
│   │   ├── me.rueegger.cargo.svg
│   │   ├── me.rueegger.cargo-symbolic.svg
│   │   └── scalable/actions/       # Custom symbolic icons
│   │       ├── cargo-ftp-symbolic.svg
│   │       ├── cargo-ftps-symbolic.svg
│   │       └── cargo-sftp-symbolic.svg
│   └── ui/
│       ├── window.ui
│       ├── file_panel.ui
│       └── site_manager_dialog.ui
├── po/
│   ├── meson.build
│   ├── POTFILES
│   ├── LINGUAS
│   ├── de.po
│   └── en.po
└── src/
    ├── meson.build
    ├── main.rs
    ├── config.rs
    ├── application.rs
    ├── file_item.rs        # GObject wrapper for file list entries
    ├── file_panel.rs       # Dual-pane file browser panel widget
    ├── keyring.rs          # Password storage via libsecret (system keyring)
    │
    ├── window/             # Main application window
    │   ├── mod.rs          # imp struct, TemplateChild fields, core setup
    │   ├── sidebar.rs      # Sidebar with saved connections
    │   ├── connection.rs   # Connect/disconnect logic
    │   ├── transfers.rs    # Transfer buttons, queue UI, enqueue logic
    │   ├── file_operations.rs  # Rename, delete, chmod, new folder
    │   ├── drag_drop.rs    # Drag-and-drop between panels
    │   ├── context_menus.rs    # Right-click context menus
    │   └── sync_nav.rs     # Synchronized navigation
    │
    ├── transfer/           # Transfer system
    │   ├── mod.rs          # Re-exports
    │   ├── item.rs         # GObject wrapper for transfer queue entries
    │   └── queue.rs        # Transfer queue (GTK-bound; decisions come from cargo-core)
    │
    ├── edit/               # GNOME side of edit sessions (folder monitors, launcher, cache)
    │   └── mod.rs
    │
    ├── dialogs/
    │   ├── mod.rs
    │   ├── chmod_dialog.rs
    │   ├── delete_dialog.rs
    │   ├── overwrite_dialog.rs  # UI only; ConflictAction etc. from cargo-core
    │   ├── rename_dialog.rs
    │   ├── new_folder_dialog.rs
    │   ├── edit_dialogs.rs  # edit-session questions
    │   └── site_manager/   # Site manager dialog
    │       ├── mod.rs      # imp struct, signals, coordination
    │       ├── form.rs     # Form population, saving, field handlers
    │       └── actions.rs  # CRUD, connect, file browser dialogs
```

### Module Splitting Convention

Large widgets are split into a directory with submodules. Each submodule uses
multiple `impl` blocks on the same type:

```rust
// In window/transfers.rs
use gtk::{glib, prelude::*, subclass::prelude::*};
use super::CargoWindow;

impl CargoWindow {
    pub(crate) fn on_upload_clicked(&self) { /* ... */ }
}
```

Key rules:
- `mod.rs` contains the `mod imp { ... }` block with all `TemplateChild` fields
- Submodules import `subclass::prelude::*` for access to `.imp()`
- Submodules import `adw::prelude::*` when using libadwaita methods
- Visibility: `pub(crate)` for methods called from other modules, `pub(super)` for internal helpers

### Custom Icons

Protocol-specific icons are bundled as GResources in `data/icons/scalable/actions/`.
They follow the `cargo-*-symbolic.svg` naming convention and are registered via
`icon_theme.add_resource_path()` in `application.rs`.

## Dependency Policy

**Always use the latest stable versions of all dependencies.** When adding or updating
a dependency, check for the newest release on crates.io and use that version. This
ensures we get the latest bug fixes, security patches, and performance improvements.

Periodically audit `Cargo.toml` and update any outdated dependencies.

Do not run a blanket `cargo update`: russh depends on release candidates of
the RustCrypto crates (e.g. `rsa 0.10.0-rc.*`), and Cargo treats newer
release candidates as compatible although they break the build. Update
specific crates with `cargo update -p <crate>` instead, then run
`scripts/vm-sources.sh`.

## Dependencies

| Crate | Version | Purpose |
|-------|---------|---------|
| gtk4 | 0.11 | GTK4 Rust bindings (feature `v4_24`) |
| libadwaita | 0.9 | Adwaita widget library (feature `v1_10`) |
| glib | 0.22 | GLib Rust bindings |
| gio | 0.22 | GIO Rust bindings |
| gettext-rs | 0.8 | Internationalization |
| suppaftp | 13.1 | FTP/FTPS client (with tokio-rustls-aws-lc-rs) |
| rustls-native-certs | 0.8 | System CA store for FTPS certificate verification |
| russh | 0.65 | SSH client (pure Rust, includes key handling and agent support) |
| russh-sftp | 4.0 | SFTP over SSH |
| tokio | 1.54 | Async runtime |
| async-channel | 2.5 | Cross-thread communication |
| async-trait | 0.1 | Async trait support |
| libsecret | 0.9 | GNOME Keyring integration (password storage) |
| thiserror | 2.0 | Derive macro for error types |
| log | 0.4 | Logging facade |
