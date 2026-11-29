#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(dirname "$SCRIPT_DIR")"
VM_NAME="cargo-dev"
# The repository is mounted here inside the VM. Build directories live in the
# VM's own home (~/build, ~/build-release, ~/flatpak): the mount is slow and
# does not support everything build tools expect (e.g. atomic renames, sed -i).
VM_REPO="/home/ubuntu/cargo"

# Regenerates cargo-sources.json (the offline crate list for the Flatpak
# build) from Cargo.lock. Run it after every dependency change; CI builds the
# Flatpak offline and fails if a crate is missing.
multipass exec "$VM_NAME" -- bash -lc "
    set -euo pipefail
    cd '$VM_REPO'
    python3 flatpak-cargo-generator.py Cargo.lock -o /tmp/cargo-sources.json
    cp /tmp/cargo-sources.json cargo-sources.json
    echo 'cargo-sources.json updated.'
"
