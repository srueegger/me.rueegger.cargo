# Screenshots und Website Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Neue Screenshots beider Apps (hell/dunkel) und eine Website mit Linux/macOS-Umschalter, Hell/Dunkel-Vergleichsregler und Mac-Inhalten.

**Architecture:** Screenshots entstehen reproduzierbar per Skript: Linux in der VM unter Xvfb mit xdotool und ImageMagick, macOS auf dem Host per `screencapture -l` auf das App-Fenster. Die Seite bleibt eine einzelne HTML-Datei; Umschalter und Regler sind kleines Vanilla-JS ohne Abhängigkeiten.

**Tech Stack:** Bash, xdotool, ImageMagick, `screencapture`, HTML/CSS/JS, AppStream-Metainfo.

**Spec:** `docs/superpowers/specs/2026-11-29-screenshots-website-design.md`

## Global Constraints

- Bilder in `docs/screenshots/`, Namen `<linux|macos>-<overview|site-manager|conflict|quicklook>-<light|dark>.png`; `screenshots/` im Projektstamm entfällt.
- Fenstergrösse 1200×750, Oberfläche englisch, nur erfundene Daten (Sites „Example Server“ und „Backup FTP“).
- Linux dunkel über `ADW_DEBUG_COLOR_SCHEME=prefer-dark`; macOS dunkel über ein Startargument, nie über die Systemeinstellung.
- macOS-Profile über `CARGO_SITES_PATH`; die echte `sites.json` wird nicht angelegt oder verändert.
- Website: Farben, Schrift, Aufbau, DE/EN bleiben; DE in du-Form; keine externen Abhängigkeiten.
- Metainfo-Screenshot-URLs: `https://raw.githubusercontent.com/srueegger/me.rueegger.cargo/main/docs/screenshots/<datei>`.
- Keine Hinweise auf KI in Commits.

## Review Focus

1. Regler ohne Maus: Tab auf den Regler, Pfeiltasten verschieben die Grenze; Screenreader liest einen Namen. → Task 4, Prüfung im Browser.
2. Schmale Bildschirme und Touch: Umschalter und Regler bleiben bedienbar bei 375 px Breite. → Task 4.
3. `localStorage` nicht verfügbar (privater Modus): Seite funktioniert trotzdem, fällt auf Erkennung zurück. → Task 4 (try/catch).
4. Layout-Sprung beim Laden der Bilder: `width`/`height` an jedem `<img>`. → Task 4.
5. Persönliche Daten in Bildern (Pfade mit Benutzernamen, Hostnamen). → Task 2 und 3: Bilder vor dem Commit ansehen.

---

### Task 1: Demo-Daten und Aufnahme-Skripte

**Files:**
- Create: `scripts/vm-screenshots.sh` (Linux, läuft vom Host, steuert die VM)
- Create: `scripts/mac-screenshots.sh` (macOS, Host)
- Create: `scripts/screenshots/demo-sites.json` (Profile für beide Plattformen, Server = VM-IP wird beim Lauf eingesetzt)

**Interfaces:**
- Produces: `scripts/vm-screenshots.sh` schreibt die sechs Linux-Bilder nach `docs/screenshots/`; `scripts/mac-screenshots.sh` startet die App mit Demo-Profilen und nimmt per `screencapture -l <fenster-id> -o` auf.

- [ ] **Step 1:** Demo-Inhalt auf dem VM-Server (Nutzer `cargotest`): Ordner `website`, `backups`, `photos`, Dateien wie `index.html`, `style.css`, `report-2026.pdf` (Platzhalterinhalt), `notes.txt`; lokal ein Demo-Ordner mit ähnlichen Namen. Das Skript legt beides an und räumt danach auf.
- [ ] **Step 2:** Linux-Ablauf im Skript: App unter `xvfb-run -s "-screen 0 1400x900x24"` starten (Demo-Profile per `XDG_CONFIG_HOME` in einem Temp-Ordner), per xdotool verbinden, einen Upload für die Übertragungsliste anstossen, Fenster mit `import -window` aufnehmen; Site Manager (Ctrl+S) und Konfliktdialog (Upload einer bestehenden Datei) ebenso; zweiter Durchlauf mit `ADW_DEBUG_COLOR_SCHEME=prefer-dark`.
- [ ] **Step 3:** macOS-Ablauf: App aus `macos/build` mit `CARGO_SITES_PATH` und `-AppleInterfaceStyle Dark` bzw. ohne starten, Fenster-ID über `CGWindowListCopyWindowInfo` (kleines Swift-Skript), `screencapture -l`. Schritte, die einen Klick brauchen (Verbinden, Quick Look), werden im Skript angekündigt; der Controller führt sie mit Computer Use aus.
- [ ] **Step 4:** Probelauf je Plattform mit einem Bild; ansehen. Erwartet: richtige Grösse, keine persönlichen Daten.
- [ ] **Step 5:** Commit `docs: screenshot scripts with demo data`.

### Task 2: Linux-Screenshots

- [ ] **Step 1:** `scripts/vm-screenshots.sh` ausführen. Erwartet: sechs PNG in `docs/screenshots/linux-*`.
- [ ] **Step 2:** Jedes Bild ansehen (Inhalt, hell/dunkel, keine persönlichen Daten, gleiche Fensterlage).
- [ ] **Step 3:** Commit `docs: new Linux screenshots`.

### Task 3: macOS-Screenshots

- [ ] **Step 1:** `scripts/mac-screenshots.sh` ausführen, Klickschritte per Computer Use. Erwartet: acht PNG in `docs/screenshots/macos-*`.
- [ ] **Step 2:** Bilder ansehen wie in Task 2. Prüfen, dass `~/Library/Application Support/cargo/sites.json` nicht existiert.
- [ ] **Step 3:** Commit `docs: macOS screenshots`.

### Task 4: Website

**Files:** Modify `docs/index.html`

**Interfaces:**
- Consumes: Bilder aus Task 2 und 3.
- Produces: Elemente mit `data-platform="linux|macos"`; Funktion `setPlatform(name)`; Komponente `.compare` (zwei `<img>`, ein `<input type="range" aria-label>`).

- [ ] **Step 1:** Umschalter unter dem Hero-Titel: zwei Knöpfe mit `aria-pressed`. Startwert: `localStorage` (in try/catch), sonst `navigator.userAgentData?.platform` oder `navigator.platform` enthält „Mac“ → `macos`, sonst `linux`.
- [ ] **Step 2:** Vergleichsregler `.compare`: dunkles Bild darüber mit `clip-path: inset(0 0 0 var(--pos))`, Griff-Linie an `--pos`, Range-Input über der ganzen Fläche (opacity 0, `cursor: ew-resize`), Startwert 50 %, Beschriftungen „Hell“/„Dunkel“ (DE) bzw. „Light“/„Dark“. `width`/`height` an jedem Bild.
- [ ] **Step 3:** Inhalte je Plattform: Hero-Bild = Übersicht; Galerie = Site Manager, Konfliktdialog (+ Quick Look bei macOS); Installation Linux = bisherige Flatpak-Schritte; Installation macOS = Download-Knopf auf die Releases, Öffnen der unsignierten App (Systemeinstellungen → Datenschutz & Sicherheit → „Trotzdem öffnen“, alternativ `xattr -dr com.apple.quarantine /Applications/Cargo.app`), Hinweise Schlüsselbund und lokales Netzwerk, Voraussetzungen (Apple Silicon, macOS 15+, Alpha). Mac-Extras (Finder-Drag-and-Drop, Quick Look) als Feature-Karten nur bei macOS.
- [ ] **Step 4:** Prüfung im Browser-Pane (lokale Datei): beide Plattformen, DE/EN, Regler mit Maus und Pfeiltasten, 375 px Breite, Seite im hellen und dunklen Farbschema. Keine Konsolenfehler.
- [ ] **Step 5:** Commit `docs(website): platform switch, light/dark slider and macOS guide`.

### Task 5: README und Metainfo

**Files:** Modify `README.md`, `data/me.rueegger.cargo.metainfo.xml.in`; Delete `screenshots/`

- [ ] **Step 1:** README: Screenshot-Tabellen auf `docs/screenshots/` umstellen, je Plattform Übersicht hell/dunkel, darunter Site Manager und Konfliktdialog.
- [ ] **Step 2:** Metainfo: `<screenshots>` mit drei Linux-Bildern (hell), erstes `type="default"`, `<caption>` englisch.
- [ ] **Step 3:** `scripts/vm-test.sh` ausführen. Erwartet: „Validation was successful“ (falls die Validierung Netzzugriff auf die noch nicht existierenden URLs verlangt und scheitert: als Ruling festhalten, Validierung mit `--no-net` wie bisher prüfen).
- [ ] **Step 4:** Commit `docs: README and metainfo use the new screenshots`.

### Task 6: Abschluss

- [ ] **Step 1:** Review des ganzen Diffs durch einen frischen Reviewer.
- [ ] **Step 2:** Befunde beheben, push auf `release-51.0`, CI grün.
