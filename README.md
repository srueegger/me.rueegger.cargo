# Cargo

A dual-pane file transfer application for GNOME, built with GTK4 and libadwaita.

## Screenshots

### Dual-Pane File Browser
Browse local and remote files side by side. Transfer files between your machine and a server with a clear, split-panel layout.

| Light | Dark |
|-------|------|
| ![App Overview](screenshots/app-overview.png) | ![App Overview Dark](screenshots/app-overview-dark.png) |

### Site Manager
Save and organize your server connections. Supports FTP, FTPS, and SFTP with password, SSH key, or agent authentication.

| Light | Dark |
|-------|------|
| ![Site Manager](screenshots/site-manager.png) | ![Site Manager Dark](screenshots/site-manager-dark.png) |

### Overwrite Confirmation
When a file already exists at the destination, choose how to handle conflicts — overwrite, skip, rename, or apply a rule to the entire queue.

| Light | Dark |
|-------|------|
| ![Overwrite Dialog](screenshots/overwrite-dialog.png) | ![Overwrite Dialog Dark](screenshots/overwrite-dialog-dark.png) |

## Features

- **Dual-pane file browser** — Browse local and remote files side by side
- **FTP/FTPS support** — Connect to FTP servers with optional TLS encryption
- **SFTP support** — Secure file transfer over SSH with key, password, or agent authentication
- **Site Manager** — Save and organize your server connections
- **Quick Connect Sidebar** — One-click access to saved connections with protocol indicators
- **Transfer Queue** — Visual progress with pause, resume, and cancel controls per transfer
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

### Releasing a New Version

Cargo follows the GNOME version scheme: `51.0` is the first release for
GNOME 51, `51.1` the next one in the same cycle.

Use the release script to bump the version across all project files:

```bash
./scripts/release.sh 51.1 "<changelog description>"
```

This updates `Cargo.toml`, `Cargo.lock`, `meson.build`, the translation files,
and adds a changelog entry to the AppStream metainfo. Pushing a `v51.1` tag
builds, signs and publishes the Flatpak for x86_64 and aarch64 through
GitHub Actions. See [TECSTUFF.md](TECSTUFF.md) for the full release flow.

## Acknowledgments

- [suppaftp](https://github.com/veeso/suppaftp) — Super FTP/FTPS client library for Rust, powering our FTP/FTPS protocol support
- [russh](https://github.com/Eugeny/russh) — Pure-Rust SSH implementation used for SFTP connections
- [Tokio](https://tokio.rs) — Asynchronous runtime for Rust, used for non-blocking network I/O

## License

Cargo is licensed under the [GNU General Public License v2.0](LICENSE).

## Author

Samuel Rüegger — [samuel@rueegger](mailto:samuel@rueegger)
