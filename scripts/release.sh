#!/usr/bin/env bash
set -euo pipefail

# Release script for Cargo (me.rueegger.cargo)
# Usage: ./scripts/release.sh <version> "<changelog description>"
# Example: ./scripts/release.sh 51.1 "Fix sorting in the transfer queue"
#
# Versioning follows GNOME: MAJOR.MINOR, where MAJOR is the GNOME runtime
# (51 = GNOME 51) and MINOR counts releases within that cycle. Cargo.toml
# needs three components, so it gets MAJOR.MINOR.0.
#
# Also bumps the macOS app in macos/project.yml.
#
# Runs on the macOS host (only python3 is needed). All edits are done by
# Python: 'sed -i' differs between GNU and BSD/macOS and fails on the
# repository mount inside the Multipass VM.

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [[ $# -lt 2 ]]; then
    echo "Usage: $0 <version> \"<changelog description>\""
    echo "Example: $0 51.1 \"Fix sorting in the transfer queue\""
    exit 1
fi

NEW_VERSION="$1"
DESCRIPTION="$2"

if ! [[ "$NEW_VERSION" =~ ^[0-9]+\.[0-9]+$ ]]; then
    echo "Error: Version must be in format MAJOR.MINOR (e.g. 51.1)"
    exit 1
fi

if [[ -z "$DESCRIPTION" ]]; then
    echo "Error: Changelog description cannot be empty"
    exit 1
fi

cd "$REPO_ROOT"

python3 - "$NEW_VERSION" "$DESCRIPTION" "$(date +%Y-%m-%d)" <<'PYEOF'
import re
import sys
from xml.sax.saxutils import escape

version, description, date = sys.argv[1:4]
cargo_version = f"{version}.0"
VERSION_RE = r"[0-9]+\.[0-9]+(?:\.[0-9]+)?"


def read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def write(path, content):
    with open(path, "w", encoding="utf-8") as f:
        f.write(content)
    print(f"  Updated {path}")


cargo = read("Cargo.toml")
match = re.search(rf'^version = "({VERSION_RE})"', cargo, flags=re.MULTILINE)
if not match:
    sys.exit("Error: Could not read current version from Cargo.toml")
current = match.group(1)
if current in (version, cargo_version):
    sys.exit(f"Error: New version ({version}) is the same as current version ({current})")

print(f"Bumping version: {current} -> {version}")
print(f"Date: {date}")
print(f"Changelog: {description}")
print()


def replace_once(path, pattern, replacement):
    content = read(path)
    new_content, count = re.subn(pattern, replacement, content, count=1, flags=re.MULTILINE)
    if count != 1:
        sys.exit(f"Error: version pattern not found in {path}")
    write(path, new_content)


replace_once("Cargo.toml", rf'^version = "{VERSION_RE}"', f'version = "{cargo_version}"')
replace_once("meson.build", rf"version: '{VERSION_RE}'", f"version: '{version}'")
for po in ("po/en.po", "po/de.po"):
    replace_once(
        po,
        rf"Project-Id-Version: cargo-app {VERSION_RE}",
        f"Project-Id-Version: cargo-app {version}",
    )

# Keep the workspace packages in Cargo.lock in step, so 'cargo test --locked'
# in CI does not fail on a stale lock file. All share the workspace version.
lock = read("Cargo.lock")
for package in ("cargo-app", "cargo-core", "cargo-ffi"):
    lock, count = re.subn(
        rf'(\[\[package\]\]\nname = "{package}"\nversion = ")({VERSION_RE})(")',
        rf"\g<1>{cargo_version}\g<3>",
        lock,
        count=1,
    )
    if count != 1:
        sys.exit(f"Error: {package} package not found in Cargo.lock")
write("Cargo.lock", lock)

# macOS app: marketing version (shown in the About panel, so MAJOR.MINOR)
# and a build number that grows with every release.
path = "macos/project.yml"
content = read(path)
build = re.search(r'^(\s*CURRENT_PROJECT_VERSION: ")([0-9]+)(")', content, flags=re.MULTILINE)
if not build:
    sys.exit(f"Error: CURRENT_PROJECT_VERSION not found in {path}")
content = content[:build.start(2)] + str(int(build.group(2)) + 1) + content[build.end(2):]
write(path, content)
replace_once(path, r'^(\s*MARKETING_VERSION: )"[^"]*"', rf'\g<1>"{version}"')

# metainfo.xml.in - prepend a new release; never touch older entries
path = "data/me.rueegger.cargo.metainfo.xml.in"
content = read(path)
if f'<release version="{version}"' in content:
    print(f"  {path}: release {version} already present - left untouched")
else:
    marker = "<releases>"
    idx = content.find(marker)
    if idx == -1:
        sys.exit(f"Error: <releases> tag not found in {path}")
    insert_at = idx + len(marker)
    block = (
        f'\n    <release version="{version}" date="{date}">\n'
        f"      <description>\n"
        f"        <p>{escape(description)}</p>\n"
        f"      </description>\n"
        f"    </release>"
    )
    write(path, content[:insert_at] + block + content[insert_at:])

print()
print(f"Done! Version bumped from {current} to {version}.")
print("Review the changes with 'git diff', then commit when ready.")
PYEOF
