#!/usr/bin/env bash
# Takes the Linux screenshots inside the VM: demo data on the test server,
# the debug build under Xvfb, xdotool for the clicks, ImageMagick for the
# captures. Called by scripts/vm-screenshots.sh; writes PNGs to $OUT.
# `vm-shoot.sh edit` takes only the "Edit Files" screenshots.
# `vm-shoot.sh demo` and `vm-shoot.sh clean` only prepare or remove the
# server's demo data (used by scripts/mac-screenshots.sh).
set -euo pipefail

REPO=/home/ubuntu/cargo
OUT="$REPO/docs/screenshots"
S=/tmp/cargo-shots
APP=~/build/src/cargo-app
export DISPLAY=:99

x() { xdotool "$@"; }

demo_data() {
    rm -rf /tmp/website
    mkdir -p /tmp/website/images /tmp/website/assets
    printf '<!doctype html>\n<title>Example</title>\n' > /tmp/website/index.html
    printf 'body { margin: 0 }\n' > /tmp/website/style.css
    head -c 18432 /dev/urandom > /tmp/website/app.js
    convert -size 960x600 gradient:'#62a0ea-#1a5fb4' -fill white -pointsize 72 \
        -gravity center -annotate 0 'Example Website' /tmp/website/images/hero.jpg
    head -c 734003 /dev/urandom > /tmp/website/report-2026.pdf
    printf 'TODO: update the team page\n' > /tmp/website/notes.txt
    truncate -s 1536M /tmp/website/release-build.tar.gz

    sudo rm -rf /home/cargotest/website
    sudo mkdir -p /home/cargotest/website/images /home/cargotest/website/backups
    sudo cp /tmp/website/index.html /tmp/website/style.css /tmp/website/app.js /home/cargotest/website/
    sudo cp /tmp/website/images/hero.jpg /home/cargotest/website/images/
    sudo sh -c 'head -c 52428800 /dev/urandom > /home/cargotest/website/backups/site-2026-11.tar.gz'
    sudo sh -c 'printf "User-agent: *\n" > /home/cargotest/website/robots.txt'
    sudo sh -c 'printf "Team page: new photos\nUpdate footer links\n" > /home/cargotest/website/todo.txt'
    sudo chown -R cargotest:cargotest /home/cargotest/website

    # Neutral host names for the Site Manager
    grep -q 'files.example.com' /etc/hosts ||
        echo '127.0.0.1 files.example.com backup.example.com' | sudo tee -a /etc/hosts >/dev/null
}

stop_editors() {   # the default text editor the VM opens on "Edit"
    pkill -f "x-terminal-emulator -e vim $S/cache" 2>/dev/null || true
    pkill -f "vim $S/cache" 2>/dev/null || true
}

cleanup() {
    stop_editors
    pkill -x cargo-app 2>/dev/null || true
    pkill -x Xvfb 2>/dev/null || true
    rm -rf /tmp/website "$S"
    sudo rm -rf /home/cargotest/website
    sudo sed -i '/files.example.com/d' /etc/hosts
}

start_app() {   # $1 = light|dark
    pkill -x cargo-app 2>/dev/null || true
    pkill -x Xvfb 2>/dev/null || true
    sleep 1
    rm -rf "$S"
    mkdir -p "$S/schemas" "$S/data/cargo" "$S/config/gtk-4.0" "$S/cache"
    glib-compile-schemas --targetdir="$S/schemas" "$REPO/data"

    # Ubuntu's libadwaita uses an orange accent; show GNOME's default blue
    local accent='#0461be'
    [ "$1" = dark ] && accent='#81b7f6'
    printf ':root { --accent-bg-color: #3584e4; --accent-fg-color: #ffffff; --accent-color: %s; }\n' \
        "$accent" > "$S/config/gtk-4.0/gtk.css"
    printf '[Settings]\ngtk-font-name=Adwaita Sans 11\n' > "$S/config/gtk-4.0/settings.ini"

    cat > "$S/data/cargo/sites.json" <<'JSON'
{"sites":[
 {"id":"demo-1","name":"Example Server","protocol":"Sftp","host":"files.example.com","port":22,"username":"cargotest","auth_method":{"KeyFile":{"path":"/home/ubuntu/cargo-it-key"}},"local_dir":"/tmp/website","remote_dir":"/home/cargotest/website","sync_browsing":false},
 {"id":"demo-2","name":"Backup FTP","protocol":"Ftp","host":"backup.example.com","port":21,"username":"backup","auth_method":"Password","local_dir":"/tmp/website","remote_dir":"/","sync_browsing":false}
]}
JSON

    setsid Xvfb :99 -screen 0 1600x1000x24 -nolisten tcp >/dev/null 2>&1 </dev/null &
    sleep 1
    local scheme=default
    [ "$1" = dark ] && scheme=prefer-dark
    GSETTINGS_SCHEMA_DIR="$S/schemas" XDG_DATA_HOME="$S/data" XDG_CONFIG_HOME="$S/config" \
        XDG_CACHE_HOME="$S/cache" \
        GSETTINGS_BACKEND=memory LANG=en_US.UTF-8 LANGUAGE=en ADW_DEBUG_COLOR_SCHEME=$scheme \
        setsid dbus-run-session -- "$APP" >"$S/app.log" 2>&1 </dev/null &
    sleep 4
    WIN=$(x search --onlyvisible --name Cargo | head -1)
    x windowsize --sync "$WIN" 1440 900 windowmove "$WIN" 0 0
    sleep 1
}

shot() {   # $1 = file name
    import -window "$WIN" "$OUT/$1"
    echo "wrote $1"
}

shoot() {   # $1 = light|dark
    local mode=$1
    sudo rm -f /home/cargotest/website/release-build.tar.gz
    start_app "$mode"

    # Connect (empty key passphrase), click "Trust" for the server key
    # (fresh known_hosts; Return would cancel)
    x mousemove 107 77 click 1; sleep 2
    x key Return; sleep 3
    x mousemove 803 564 click 1; sleep 4

    # Overview with a running upload
    x mousemove 360 313 click 1; sleep 0.5
    x key ctrl+u; sleep 2
    shot "linux-overview-$mode.png"
    while pgrep -u cargotest -f 'sftp-server' >/dev/null && \
          [ "$(sudo stat -c %s /home/cargotest/website/release-build.tar.gz 2>/dev/null || echo 0)" -lt 1610612736 ]; do
        sleep 1
    done
    sleep 2

    # Conflict dialog: upload a file the server already has
    x mousemove 360 245 click 1; sleep 0.5
    x key ctrl+u; sleep 2
    shot "linux-conflict-$mode.png"
    x key Escape; sleep 1

    # Site Manager with a site selected
    x key ctrl+s; sleep 2
    x mousemove 412 320 click 1; sleep 1
    shot "linux-site-manager-$mode.png"
    x key Escape; sleep 1
}

shoot_edit() {   # $1 = light|dark
    local mode=$1
    start_app "$mode"
    x mousemove 107 77 click 1; sleep 2
    x key Return; sleep 3
    x mousemove 803 564 click 1; sleep 4

    # Edit todo.txt and robots.txt (right-click, "Edit"), then close the
    # editors the VM opened; the saves are simulated on the local copies
    x mousemove 908 347 click 3; sleep 1
    x mousemove 879 402 click 1; sleep 3
    x mousemove 914 279 click 3; sleep 1
    x mousemove 885 334 click 1; sleep 3
    stop_editors; sleep 1
    rm -f "$S"/cache/cargo/edit/*/.*.swp

    # robots.txt: saved, "Don't Upload"; todo.txt: saved, question open
    printf 'Disallow: /backups/\n' >> "$S"/cache/cargo/edit/2/robots.txt; sleep 3
    x mousemove 720 543 click 1; sleep 1
    printf 'Publish the November report\n' >> "$S"/cache/cargo/edit/1/todo.txt; sleep 3
    x mousemove 1100 500; sleep 0.5
    shot "linux-edit-$mode.png"
}

case "${1:-}" in
    demo)  demo_data ;;
    clean) cleanup ;;
    edit)
        trap cleanup EXIT
        mkdir -p "$OUT"
        demo_data
        shoot_edit light
        shoot_edit dark
        ;;
    *)
        trap cleanup EXIT
        mkdir -p "$OUT"
        demo_data
        shoot light
        shoot dark
        shoot_edit light
        shoot_edit dark
        ;;
esac
