#!/usr/bin/env bash
# Builds cargo-ffi for the macOS app and generates its Swift bindings into
# macos/Generated. Usage: scripts/mac-build-core.sh [debug|release]
# Xcode calls it with $CONFIGURATION (Debug/Release) as a pre-build step.
set -euo pipefail

# Xcode run scripts get a minimal PATH; rustup from Homebrew is keg-only.
export PATH="/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin:$HOME/.cargo/bin:$PATH"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="$ROOT/macos/Generated"
TARGET=aarch64-apple-darwin

case "$(printf '%s' "${1:-debug}" | tr '[:upper:]' '[:lower:]')" in
    debug)
        PROFILE=debug
        FLAGS=(--features test-support)
        ;;
    release)
        PROFILE=release
        FLAGS=(--release)
        ;;
    *)
        echo "usage: $0 [debug|release]" >&2
        exit 2
        ;;
esac

cd "$ROOT"
cargo build -p cargo-ffi --target "$TARGET" "${FLAGS[@]}"
LIB="$ROOT/target/$TARGET/$PROFILE/libcargo_ffi.a"

mkdir -p "$OUT"
cargo run -q -p cargo-ffi --bin uniffi-bindgen -- \
    generate --library "$LIB" --language swift --out-dir "$OUT"
# Clang finds a module in an include path only as module.modulemap.
cp "$OUT/cargo_ffiFFI.modulemap" "$OUT/module.modulemap"
ln -sf "$LIB" "$OUT/libcargo_ffi.a"
