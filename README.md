# Cargo

A dual-pane file transfer application for GNOME, built with GTK4 and libadwaita.
A native macOS app (alpha) is available as well, see [macOS (Alpha)](#macos-alpha).

## Screenshots

The website shows every screenshot with a light/dark slider:
[srueegger.github.io/me.rueegger.cargo](https://srueegger.github.io/me.rueegger.cargo/).

### Linux (GNOME)

| Light | Dark |
|-------|------|
| ![Overview on Linux](docs/screenshots/linux-overview-light.png) | ![Overview on Linux, dark](docs/screenshots/linux-overview-dark.png) |
| ![Site Manager on Linux](docs/screenshots/linux-site-manager-light.png) | ![Site Manager on Linux, dark](docs/screenshots/linux-site-manager-dark.png) |
| ![Conflict dialog on Linux](docs/screenshots/linux-conflict-light.png) | ![Conflict dialog on Linux, dark](docs/screenshots/linux-conflict-dark.png) |
| ![Editing a server file on Linux](docs/screenshots/linux-edit-light.png) | ![Editing a server file on Linux, dark](docs/screenshots/linux-edit-dark.png) |

### macOS (Alpha)

| Light | Dark |
|-------|------|
| ![Overview on macOS](docs/screenshots/macos-overview-light.png) | ![Overview on macOS, dark](docs/screenshots/macos-overview-dark.png) |
| ![Site Manager on macOS](docs/screenshots/macos-site-manager-light.png) | ![Site Manager on macOS, dark](docs/screenshots/macos-site-manager-dark.png) |
| ![Quick Look from the server](docs/screenshots/macos-quicklook-light.png) | ![Quick Look from the server, dark](docs/screenshots/macos-quicklook-dark.png) |
| ![Editing a server file on macOS](docs/screenshots/macos-edit-light.png) | ![Editing a server file on macOS, dark](docs/screenshots/macos-edit-dark.png) |

## Features

- **Dual-pane file browser** — Browse local and remote files side by side
- **FTP/FTPS support** — Connect to FTP servers with optional TLS encryption
- **SFTP support** — Secure file transfer over SSH with key, password, or agent authentication
- **Site Manager** — Save and organize your server connections
- **Quick Connect Sidebar** — One-click access to saved connections with protocol indicators
- **Transfer Queue** — Visual progress for every queued transfer, with speed and remaining time
- **Pause and Resume** — Pause, resume, cancel and retry transfers; resuming continues where the file stopped
- **Works While Transferring** — Transfers run over their own connection, so the file lists stay usable
- **SFTP Server Key Verification** — Trust on first use, with a clear warning when a server's key changes
- **Edit Remote Files** — Open a server file in your default app; saving uploads it again (Cargo asks first, once per file if you like) and never silently overwrites a file someone else changed on the server (with FTP, a change of the same size within the same minute can go unnoticed). Open files are listed above the transfer queue
- **New Folder** — Create folders in both lists with Ctrl+Shift+N (Cmd+Shift+N on macOS)
- **Synchronized Navigation** — Optionally keep both panels in sync when changing directories
- **GNOME Integration** — Follows GNOME Human Interface Guidelines with native libadwaita look

## Installation

### From Flatpak Repository

```bash
# Add the repository
flatpak remote-add --if-not-exists rueegger-dev https://flatpak.rueegger.dev/rueegger-dev.flatpakrepo

# Install Cargo
flatpak install rueegger-dev me.rueegger.cargo
```

Builds are available for x86_64 and ARM (aarch64) and use the GNOME 51 runtime.

<!--
Publish this section once the FlatPark pull request for me.rueegger.cargo
is merged (package files: packaging/flatpark/me.rueegger.cargo/).

### From FlatPark

Cargo is also available from [FlatPark](https://flatpark.org/apps/me.rueegger.cargo/),
which installs the official Linux archive attached to each GitHub release
(`Cargo-<version>-linux-<arch>.tar.xz`):

```bash
flatpak remote-add --if-not-exists --user flatpark https://dl.flatpark.org/flatpark.flatpakrepo
flatpak install --user flatpark me.rueegger.cargo
```

Both sources install the same app ID; use one of them.
-->

### macOS (Alpha)

A native macOS app (SwiftUI, Apple Silicon, macOS 15 or newer) shares the
FTP/FTPS/SFTP core with the GNOME app. It is an alpha and not notarized.

1. Download `Cargo-<version>-macos-arm64.zip` from the
   [Releases page](https://github.com/srueegger/me.rueegger.cargo/releases),
   unzip it and move `Cargo.app` to `/Applications`.
2. The first launch is blocked by Gatekeeper because the app is only
   ad-hoc signed. Open **System Settings → Privacy & Security**, scroll to
   the message about Cargo and click **Open Anyway**.
3. Alternatively, remove the quarantine flag in the Terminal:

```bash
xattr -dr com.apple.quarantine /Applications/Cargo.app
```

Good to know:

- After every update macOS asks again for access to the passwords saved in
  the keychain, because the app has only an ad-hoc signature.
- The first connection to a server on the local network asks for the
  **Local Network** permission. Allow it, otherwise connections fail with
  "No route to host" (it can be changed later under **System Settings →
  Privacy & Security → Local Network**).

To build it yourself, run `scripts/mac-setup.sh` once (Rust, xcodegen), then
`scripts/mac-build.sh`. The ZIP ends up in `dist/`.

### Building from Source

Requirements:
- Rust (stable toolchain)
- Meson >= 1.1
- GTK4 >= 4.24
- libadwaita >= 1.10
- libsecret >= 0.20
- gettext

```bash
meson setup build
meson compile -C build
meson install -C build
```

On macOS the project is built in a Multipass VM (Ubuntu 26.10, GNOME 51):

```bash
scripts/vm-setup.sh            # one-time
scripts/vm-build.sh
scripts/vm-test.sh
scripts/vm-protocol-test.sh    # FTP/FTPS/SFTP tests against local servers in the VM
scripts/vm-flatpak.sh
```

Flatpak builds for x86_64 and aarch64 are produced by GitHub Actions.

## Contributing

### Project Structure

The code is a Cargo workspace:

- `core/` (`cargo-core`): FTP, FTPS and SFTP, connections, saved sites and
  transfer decisions. It has no GTK or GNOME dependencies.
- `src/` (`cargo-app`): the GNOME app built with GTK 4 and libadwaita.
- `ffi/` (`cargo-ffi`): UniFFI bindings of the core for Swift.
- `macos/`: the native macOS app (SwiftUI), project generated with XcodeGen.

### Releasing a New Version

Cargo follows the GNOME version scheme: `51.0` is the first release for
GNOME 51, `51.1` the next one in the same cycle.

Use the release script to bump the version across all project files:

```bash
./scripts/release.sh 51.1 "<changelog description>"
```

This updates `Cargo.toml`, `Cargo.lock`, `meson.build`, the translation files,
`macos/project.yml` (version and build number), and adds a changelog entry to
the AppStream metainfo. Pushing a `v51.1` tag builds, signs and publishes the
Flatpak for x86_64 and aarch64 through GitHub Actions. The same run builds
the macOS ZIP and attaches it to a draft GitHub release. See [TECSTUFF.md](TECSTUFF.md) for the full release flow.

## Acknowledgments

- [suppaftp](https://github.com/veeso/suppaftp) — Super FTP/FTPS client library for Rust, powering our FTP/FTPS protocol support
- [russh](https://github.com/Eugeny/russh) — Pure-Rust SSH implementation used for SFTP connections
- [Tokio](https://tokio.rs) — Asynchronous runtime for Rust, used for non-blocking network I/O

## License

Cargo is licensed under the [GNU General Public License v2.0](LICENSE).

## Author

Samuel Rüegger — [samuel@rueegger](mailto:samuel@rueegger)
