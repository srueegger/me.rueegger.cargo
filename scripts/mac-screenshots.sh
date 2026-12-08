#!/usr/bin/env bash
# Helper for the macOS screenshots (docs/screenshots/macos-*.png).
#
#   scripts/mac-screenshots.sh prepare        demo data on the VM server and in
#                                             /tmp/website, demo profiles
#   scripts/mac-screenshots.sh launch light   start the debug build with the
#   scripts/mac-screenshots.sh launch dark    demo profiles, forced appearance
#   scripts/mac-screenshots.sh shot NAME      capture the Cargo window (needs
#                                             Screen Recording permission;
#                                             without it, capture the window
#                                             with any tool and save it as NAME)
#   scripts/mac-screenshots.sh clean          remove demo data and profiles
#
# Clicks between the steps (connect, upload, Site Manager, Quick Look, Edit)
# are done by hand. The real sites.json stays untouched: profiles come from
# CARGO_SITES_PATH. `launch dark` passes -AppleInterfaceStyle Dark, which
# macOS 27 ignores; there the system appearance has to be dark instead. The
# app's preferences (window frame, sidebar, hidden files) are saved by
# `prepare` and restored by `clean`. `launch` and `clean` quit a running Cargo.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="$ROOT/macos/build/Build/Products/Debug/Cargo.app"
OUT="$ROOT/docs/screenshots"
WORK="${TMPDIR:-/tmp}/cargo-mac-shots"
VM_NAME="cargo-dev"

window_id() {
    swift - <<'SWIFT'
import CoreGraphics
let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []
let ids = list.filter { ($0[kCGWindowOwnerName as String] as? String) == "Cargo" && ($0[kCGWindowLayer as String] as? Int) == 0 }
    .sorted { (($0[kCGWindowBounds as String] as? [String: Double])?["Width"] ?? 0) > (($1[kCGWindowBounds as String] as? [String: Double])?["Width"] ?? 0) }
    .compactMap { $0[kCGWindowNumber as String] as? Int }
if let id = ids.first { print(id) }
SWIFT
}

case "${1:-}" in
    prepare)
        multipass exec "$VM_NAME" -- bash /home/ubuntu/cargo/scripts/screenshots/vm-shoot.sh demo
        rm -rf "$WORK" /tmp/website
        mkdir -p "$WORK"
        # Keep the real preferences; the debug build shares the bundle ID
        if defaults export me.rueegger.cargo "$WORK/prefs.plist" 2>/dev/null; then
            echo "saved preferences"
        else
            touch "$WORK/no-prefs"
        fi
        multipass transfer -r "$VM_NAME":/tmp/website /tmp/website
        multipass transfer "$VM_NAME":/home/ubuntu/cargo-it-key "$WORK/demo-key"
        chmod 600 "$WORK/demo-key"
        HOST="$(multipass info "$VM_NAME" --format csv | awk -F, 'NR==2 {print $5}')"
        cat > "$WORK/sites.json" <<JSON
{"sites":[
 {"id":"demo-1","name":"Example Server","protocol":"Sftp","host":"$HOST","port":22,"username":"cargotest","auth_method":{"KeyFile":{"path":"$WORK/demo-key"}},"local_dir":"/tmp/website","remote_dir":"/home/cargotest/website","sync_browsing":false},
 {"id":"demo-2","name":"Backup FTP","protocol":"Ftp","host":"backup.example.com","port":21,"username":"backup","auth_method":"Password","local_dir":"/tmp/website","remote_dir":"/","sync_browsing":false}
]}
JSON
        echo "prepared $WORK"
        ;;
    launch)
        osascript -e 'tell application id "me.rueegger.cargo" to quit' 2>/dev/null || true
        sleep 1
        defaults write me.rueegger.cargo "NSWindow Frame main" "120 80 1440 900 0 0 1710 1074 "
        # Forced per app, whatever the system appearance is
        STYLE=(-NSRequiresAquaSystemAppearance YES)
        [ "${2:-light}" = dark ] && STYLE=(-AppleInterfaceStyle Dark)
        open -n "$APP" --env CARGO_SITES_PATH="$WORK/sites.json" \
            --args -AppleLanguages '(en)' ${STYLE[@]+"${STYLE[@]}"}
        sleep 3
        echo "window $(window_id)"
        ;;
    shot)
        mkdir -p "$OUT"
        screencapture -l "$(window_id)" -o -x "$OUT/$2"
        sips -g pixelWidth -g pixelHeight "$OUT/$2" | tail -2
        ;;
    clean)
        osascript -e 'tell application id "me.rueegger.cargo" to quit' 2>/dev/null || true
        multipass exec "$VM_NAME" -- bash /home/ubuntu/cargo/scripts/screenshots/vm-shoot.sh clean
        if [ -f "$WORK/prefs.plist" ]; then
            defaults delete me.rueegger.cargo 2>/dev/null || true
            defaults import me.rueegger.cargo "$WORK/prefs.plist"
            echo "restored preferences"
        elif [ -f "$WORK/no-prefs" ]; then
            defaults delete me.rueegger.cargo 2>/dev/null || true
        fi
        rm -rf "$WORK" /tmp/website "${TMPDIR:-/tmp}"/cargo-preview
        echo cleaned
        ;;
    *)
        sed -n '2,14p' "$0"
        exit 2
        ;;
esac
