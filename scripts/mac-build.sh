#!/usr/bin/env bash
# Builds the release ZIP of the native macOS app (arm64, ad-hoc signed).
# Usage: scripts/mac-build.sh
# Output: dist/Cargo-<X.Y>-macos-arm64.zip (the path is printed last).
set -euo pipefail

export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

VERSION="$(sed -n 's/^ *MARKETING_VERSION: *"\(.*\)"/\1/p' macos/project.yml | head -n 1)"
if [ -z "$VERSION" ]; then
    echo "MARKETING_VERSION not found in macos/project.yml" >&2
    exit 1
fi

scripts/mac-build-core.sh release

cd macos
xcodegen
# The Xcode pre-build step builds the core again, in the Release profile.
xcodebuild -scheme Cargo -configuration Release \
    -destination 'platform=macOS,arch=arm64' \
    -derivedDataPath build build

APP="$ROOT/macos/build/Build/Products/Release/Cargo.app"
test -d "$APP"

# No Developer ID: ad-hoc signature, users open the app once via
# System Settings > Privacy & Security.
codesign --force --deep -s - "$APP"

mkdir -p "$ROOT/dist"
ZIP="$ROOT/dist/Cargo-$VERSION-macos-arm64.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"

echo "$ZIP"
