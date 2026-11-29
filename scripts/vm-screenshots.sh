#!/usr/bin/env bash
# Takes the Linux screenshots for README and website in the VM and writes
# them to docs/screenshots/linux-*.png. Needs a debug build
# (scripts/vm-build.sh) and the test servers (scripts/vm-protocol-test.sh).
set -euo pipefail

VM_NAME="cargo-dev"
multipass exec "$VM_NAME" -- bash /home/ubuntu/cargo/scripts/screenshots/vm-shoot.sh
