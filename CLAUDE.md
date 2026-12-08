# Development Notes for Claude Code

Full technical documentation: [TECSTUFF.md](TECSTUFF.md). The points below are
the ones that matter before running anything.

## Environment
- Development host: macOS (Apple Silicon)
- **The GNOME app is not built on the host.** There is no Meson or
  flatpak-builder on the Mac. Linux builds run in the Multipass VM
  `cargo-dev` (Ubuntu 26.10, GNOME 51: GTK 4.24, libadwaita 1.10) through
  `scripts/vm-*.sh`.
- **The macOS app is built on the host** (Xcode, Rust via Homebrew rustup,
  xcodegen): `scripts/mac-setup.sh` once, `scripts/mac-build-core.sh` (core
  and Swift bindings), `scripts/mac-build.sh` (release ZIP in `dist/`). Tests:
  `cd macos && xcodegen && TEST_RUNNER_CARGO_SKIP_KEYCHAIN_TESTS=1 xcodebuild test -scheme Cargo -destination 'platform=macOS,arch=arm64' -derivedDataPath build`
- The repo is mounted at `/home/ubuntu/cargo`. Build dirs stay in the VM's own
  home (`~/build`, `~/build-release`, `~/flatpak`); `sed -i` fails on the mount.
- The VM has no graphical session: UI checks run under
  `dbus-run-session -- xvfb-run -a`.
- The VM disk is tight (29 GB): check `df -h /` before a Flatpak build.
  `~/build/target` grows with every build (15 GB after a release cycle);
  it is only a cache and can be deleted (`rm -rf ~/build/target`). A full
  disk shows up as a linker error ("No space left on device").
- The VM clock drifts behind the Mac (NTP does not sync). Meson then
  rejects files edited on the host ("Clock skew detected"); fix with
  `multipass exec cargo-dev -- sudo date -u -s "@$(date +%s)"`.
- Flatpaks built in the VM are aarch64 test builds only. Published builds
  (x86_64 + aarch64) come from `.github/workflows/flatpak.yml`.

## App Identity
- App ID: `me.rueegger.cargo`, binary `cargo-app`
- GitHub: `srueegger/me.rueegger.cargo`

## Code Layout
- Cargo workspace: `cargo-core` in `core/` (protocols, `ConnectionHandle`,
  site profiles, transfer queue, folder expansion, local listing, conflict
  decisions, `format_size`) and the GNOME app `cargo-app` in `src/`
- `cargo-core` must stay free of GTK, GLib, libsecret and gettext: it is
  also the base of the native macOS frontend in `macos/` (via `ffi/`). It
  must equally stay free of UniFFI and Apple frameworks; those belong in
  `ffi/` and `macos/`. CI and `scripts/vm-test.sh` check the GNOME part
  with `cargo tree`.
- Still GTK-bound in the app: keyring and all UI. `src/transfer/queue.rs`
  only mirrors the core queue's events into GTK.
- `ffi/` (`cargo-ffi`, UniFFI) wraps the core for the SwiftUI app in `macos/`
  (XcodeGen `project.yml`, generated bindings in `macos/Generated`, ignored)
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
- Before a release, check `Cargo.lock` against the advisory database (no
  `cargo-audit` on the host: a batch query of all registry packages to
  `https://api.osv.dev/v1/querybatch` works) and update the affected crates
  one by one. `chrono` (via russh-util) and `basic-toml` (via UniFFI) are
  flagged as unmaintained; that needs no action on our side.
- `cargo test` outside Meson needs `APP_ID`, `GETTEXT_PACKAGE`, `LOCALEDIR`
  and `PKGDATADIR` set (`src/config.rs` uses `env!()`); `scripts/vm-test.sh`
  and CI do that

## Versioning
- GNOME scheme since 51.0: `MAJOR.MINOR`, MAJOR = GNOME runtime (51 = GNOME 51),
  MINOR = releases within that cycle. Releases before were 0.x.
- `Cargo.toml` carries `MAJOR.MINOR.0`; the About dialog strips the `.0`
- Version bump: `scripts/release.sh X.Y "changelog"` (Python, runs on the
  host; updates Cargo.toml, Cargo.lock, meson.build, po files, metainfo and
  `macos/project.yml`: `MARKETING_VERSION` X.Y, `CURRENT_PROJECT_VERSION` +1)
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

## Distribution
- **Flatpak is the only distribution method for Linux**, repository
  `https://flatpak.rueegger.dev` (shared with Boot Mate)
- The macOS app (alpha, ad-hoc signed, not notarized) is a ZIP attached to
  the GitHub release by the `release-assets` job (tags only, after `test`,
  `build` and `macos`; the only job with `contents: write`), together with
  the two Linux tarballs for the FlatPark package
- Publishing is done by GitHub Actions on a `v*` tag, gated by the
  environment `flatpak-publish` (required reviewer)
- Never read, print or pipe the GPG signing key or SSH deploy keys in this
  session. Secret setup commands are handed to the user to run.

## Git Commits
- No traces of Claude/AI in commits, PRs or issues
- Do NOT use `Co-Authored-By: Claude` or similar attribution
