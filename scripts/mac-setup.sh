#!/usr/bin/env bash
# Sets up the toolchain for the native macOS app on the Mac host:
# Rust (via rustup) and xcodegen. Safe to run repeatedly.
set -euo pipefail

BREW="$(command -v brew || true)"
if [ -z "$BREW" ] && [ -x /opt/homebrew/bin/brew ]; then
    BREW=/opt/homebrew/bin/brew
fi
if [ -z "$BREW" ]; then
    echo "Homebrew is required: https://brew.sh" >&2
    exit 1
fi
eval "$("$BREW" shellenv)"

for formula in rustup xcodegen; do
    if "$BREW" list --formula "$formula" >/dev/null 2>&1; then
        echo "$formula: already installed"
    else
        "$BREW" install "$formula"
    fi
done

# rustup from Homebrew is keg-only; its proxies live in opt/rustup/bin.
export PATH="$("$BREW" --prefix rustup)/bin:$HOME/.cargo/bin:$PATH"

rustup default stable
rustup target add aarch64-apple-darwin

echo
echo "Done. If cargo is not found in new shells, add this to your profile:"
echo "  export PATH=\"$("$BREW" --prefix rustup)/bin:\$PATH\""
