#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(dirname "$SCRIPT_DIR")"
VM_NAME="cargo-dev"
# The repository is mounted here inside the VM. Build directories live in the
# VM's own home (~/build, ~/build-release, ~/flatpak): the mount is slow and
# does not support everything build tools expect (e.g. atomic renames, sed -i).
VM_REPO="/home/ubuntu/cargo"

multipass exec "$VM_NAME" -- bash -lc "
    set -euo pipefail
    cd '$VM_REPO'
    if [ ! -d ~/build ]; then
        meson setup ~/build .
    fi
    # src/config.rs reads these via env!(); normally Meson sets them.
    APP_ID=me.rueegger.cargo GETTEXT_PACKAGE=cargo-app \\
        LOCALEDIR=/usr/local/share/locale PKGDATADIR=/usr/local/share/cargo-app \\
        CARGO_TARGET_DIR=~/build/target cargo test --workspace --locked
    # The core is shared with other frontends and must not pull in GTK.
    if cargo tree -p cargo-core -e normal --locked | grep -E -i '\\b(glib|gio|gtk4?|libadwaita|libsecret|gettext-rs)\\b'; then
        echo 'cargo-core depends on a GNOME library' >&2
        exit 1
    fi
    meson compile -C ~/build
    meson test -C ~/build --print-errorlogs
    appstreamcli validate --no-net ~/build/data/me.rueegger.cargo.metainfo.xml
"
