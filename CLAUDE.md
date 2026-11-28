# Development Notes for Claude Code

Full technical documentation: [TECSTUFF.md](TECSTUFF.md). The points below are
the ones that matter before running anything.

## Environment
- Development host: macOS (Apple Silicon)
- **Nothing is built on the host.** There is no Rust, Meson or flatpak-builder
  on the Mac. Builds run in the Multipass VM `cargo-dev` (Ubuntu 26.10,
  GNOME 51: GTK 4.24, libadwaita 1.10) through `scripts/vm-*.sh`.
- The repo is mounted at `/home/ubuntu/cargo`. Build dirs stay in the VM's own
  home (`~/build`, `~/build-release`, `~/flatpak`); `sed -i` fails on the mount.
- The VM has no graphical session: UI checks run under
  `dbus-run-session -- xvfb-run -a`.
- Flatpaks built in the VM are aarch64 test builds only. Published builds
  (x86_64 + aarch64) come from `.github/workflows/flatpak.yml`.

## App Identity
- App ID: `me.rueegger.cargo`, binary `cargo-app`
- GitHub: `srueegger/me.rueegger.cargo`

## Code Layout
- Cargo workspace: `cargo-core` in `core/` (protocols, `ConnectionHandle`,
  site profiles, transfer queue, folder expansion, local listing, conflict
  decisions, `format_size`) and the GNOME app `cargo-app` in `src/`
- `cargo-core` must stay free of GTK, GLib, libsecret and gettext: it is the
  base for a possible native macOS frontend. CI and `scripts/vm-test.sh`
  check this with `cargo tree`.
- Still GTK-bound in the app: keyring and all UI. `src/transfer/queue.rs`
  only mirrors the core queue's events into GTK.
- Core tests use `MemoryProtocol` (`core/src/testing.rs`), an in-memory
  server, via `ConnectionHandle::from_protocol`

## Build System
- Meson + Cargo, Flatpak runtime GNOME 51 (GTK 4.24, libadwaita 1.10)
- Minimums in `meson.build` and the crate features (`v4_24`, `v1_10`) move
  with the runtime
- After every `Cargo.lock` change: `scripts/vm-sources.sh` (regenerates the
  committed `cargo-sources.json`; the Flatpak builds offline)
- **No blanket `cargo update`**: it pulls newer RustCrypto release candidates
  under russh (e.g. `rsa 0.10.0-rc.*`) that do not compile. Use
  `cargo update -p <crate>`.
- `cargo test` outside Meson needs `APP_ID`, `GETTEXT_PACKAGE`, `LOCALEDIR`
  and `PKGDATADIR` set (`src/config.rs` uses `env!()`); `scripts/vm-test.sh`
  and CI do that

## Versioning
- GNOME scheme since 51.0: `MAJOR.MINOR`, MAJOR = GNOME runtime (51 = GNOME 51),
  MINOR = releases within that cycle. Releases before were 0.x.
- `Cargo.toml` carries `MAJOR.MINOR.0`; the About dialog strips the `.0`
- Version bump: `scripts/release.sh X.Y "changelog"` (Python, runs on the
  host; updates Cargo.toml, Cargo.lock, meson.build, po files, metainfo)
- Release branches are named `release-X.Y`, tags `vX.Y`

## Testing
- `scripts/vm-test.sh`: cargo test for the workspace, core dependency check,
  meson tests (desktop file, schema, metainfo), appstream validation
- `scripts/vm-protocol-test.sh`: FTP, FTPS and SFTP (password + key file)
  integration tests in `core/src/protocol/tests.rs` against vsftpd and OpenSSH in
  the VM. Run after every change to `core/src/protocol/` or to suppaftp, russh,
  russh-sftp.
- FTPS verifies server certificates against the system store
  (`rustls-native-certs`); the test setup trusts a throwaway CA inside the VM
- Known gap: SFTP accepts every host key (`check_server_key` is a TODO)

## Distribution
- **Flatpak is the only distribution method**, repository
  `https://flatpak.rueegger.dev` (shared with Boot Mate)
- Publishing is done by GitHub Actions on a `v*` tag, gated by the
  environment `flatpak-publish` (required reviewer)
- Never read, print or pipe the GPG signing key or SSH deploy keys in this
  session. Secret setup commands are handed to the user to run.

## Git Commits
- No traces of Claude/AI in commits, PRs or issues
- Do NOT use `Co-Authored-By: Claude` or similar attribution
