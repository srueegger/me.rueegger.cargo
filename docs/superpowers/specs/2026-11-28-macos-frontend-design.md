# Cargo für macOS – Design

Stand: 28.11.2026 · Status: Entwurf zur Freigabe

## Absicht und Warum

Cargo, der FTP/FTPS/SFTP-Client mit zwei Dateilisten, soll zusätzlich als
**native macOS-App** existieren: eine Oberfläche, die sich wie eine Mac-App
anfühlt, nicht wie eine portierte GNOME-App. Darunter läuft derselbe
Rust-Kern (`cargo-core`) wie in der Linux-App.

- **Hauptnutzer ist Samuel selbst**: Die App muss seinen Alltag mit FTP/FTPS/SFTP
  auf dem Mac tragen und einen anderen Client ersetzen können.
- **Sie wird öffentlich angeboten** wie die Linux-App, zunächst als „Alpha“.
- Linux- und Mac-Version sollen **denselben Funktionsumfang** und **dieselbe
  Versionsnummer** haben.

## Ziele

1. Native Mac-App mit vollem Funktionsumfang der Linux-App 51.x:
   - zwei Dateilisten nebeneinander (links lokal, rechts remote)
   - Sidebar mit gespeicherten Verbindungen, Verbinden/Trennen per Klick,
     Kontextmenü (Trennen / Bearbeiten / Löschen), Platzhalter wenn leer
   - Verbindungsverwaltung (Site Manager): FTP, FTPS, SFTP; Passwort,
     Schlüsseldatei (mit Passphrase), SSH-Agent
   - Passwörter im Schlüsselbund; Verbinden ohne Rückfrage, wenn gespeichert
   - Transfer-Warteschlange mit Fortschritt je Datei, Ordner rekursiv,
     Benachrichtigung am Ende, App bleibt bei laufenden Transfers aktiv.
     Massgeblich ist das tatsächliche Verhalten der Linux-App: Pause,
     Fortsetzen und Abbrechen einzelner Transfers, die die README nennt, gibt
     es im Code nicht und sind nicht Teil dieses Projekts.
   - Dialog „Datei existiert bereits“ mit allen fünf Aktionen und „für die
     ganze Warteschlange übernehmen“
   - Umbenennen, Löschen (auch rekursiv), Rechte ändern (auch rekursiv),
     Ordner anlegen – lokal und remote wie in der Linux-App
   - Drag-and-drop zwischen den Listen (startet Up-/Download)
   - synchrone Navigation, versteckte Dateien ein/aus, Aktualisieren
   - Tastenkürzel entsprechend der Linux-App (siehe unten)
   - Deutsch und Englisch
2. Zusätzlich auf dem Mac:
   - **Drag-and-drop mit dem Finder** in beide Richtungen
   - **Vorschau mit Leertaste** (Quick Look), lokal und remote
3. Die Transfer-Warteschlange wandert in `cargo-core`; die Linux-App nutzt sie
   danach ebenfalls. Beide Oberflächen verhalten sich gleich.

## Nicht-Ziele

- Mac App Store, App-Sandbox
- Intel-Macs (nur Apple Silicon, `arm64`)
- Developer-ID-Signatur und Notarisierung (kommt später, der Build wird dafür
  vorbereitet)
- iOS/iPadOS
- Neue Funktionen, die es unter Linux nicht gibt (ausser Finder-Drag und
  Quick Look)

## Anti-Ziele (Misserfolg, auch wenn es technisch läuft)

- Die Mac-App sieht aus oder verhält sich wie eine GNOME-App.
- Linux- und Mac-Version verhalten sich bei Transfers, Konflikten oder
  Profilen unterschiedlich, weil Logik doppelt implementiert wurde.
- `cargo-core` bekommt Abhängigkeiten auf Apple- oder GNOME-Bibliotheken.
- Die Linux-App verändert durch den Umbau ihr Verhalten oder verliert
  Funktionen.
- Grosse Ordner (10'000+ Einträge) machen die Mac-App träge.

## Rahmenbedingungen

- **Plattform:** macOS 15 oder neuer, nur Apple Silicon.
- **Bauen:** Die Mac-App wird direkt auf dem Mac gebaut (Xcode 27.2 ist
  installiert; Rust über `rustup` muss auf dem Mac installiert werden). Die
  Linux-Seite baut weiterhin nur in der Multipass-VM.
- **Vertrieb:** ZIP mit `Cargo.app` am GitHub-Release, **ad-hoc signiert**
  (`codesign -s -`), nicht notarisiert. Dazu eine Anleitung zum Öffnen:
  einmal starten → Systemeinstellungen → Datenschutz & Sicherheit →
  „Trotzdem öffnen“, alternativ `xattr -dr com.apple.quarantine`.
  Rechtsklick → „Öffnen“ reicht seit macOS 15 nicht mehr.
- **Version:** gleiches GNOME-Schema wie Linux (51.0, 51.1, …); ein Tag
  `vX.Y` erzeugt Flatpaks und Mac-App.
- **Ohne Sandbox:** SSH-Agent (`SSH_AUTH_SOCK`), Schlüsseldateien und lokale
  Pfade funktionieren wie unter Linux. Hardened Runtime wird erst mit der
  Notarisierung nötig.
- **Bundle-ID:** `me.rueegger.cargo`, App-Name „Cargo“.
- Keine Hinweise auf KI in Commits, PRs oder Dokumenten (globale Regel).

## Approaches (gewählt: A)

Untersucht wurden:

- **A) SwiftUI mit AppKit-Dateilisten** – SwiftUI für Fenster, Sidebar,
  Dialoge, Site Manager und Warteschlange; die zwei Dateilisten als
  `NSTableView` (eingebettet per `NSViewRepresentable`). **Gewählt.**
- **B) Reines AppKit** – maximal ausgereift für Dateimanager, aber deutlich
  mehr Code für Formulare und Dialoge und älterer Stil.
- **C) Oberfläche in Rust über `objc2`** – eine Sprache, aber sehr umständlich
  und schwer zu pflegen. Verworfen.
- **Reines SwiftUI** – per Wegwerf-Test geprüft (28.11.2026) und verworfen:
  - Scrollen durch 2×10'000 Einträge flüssig (max. 30 ms Hänger).
  - Sortieren von 10'000 Einträgen: 200–320 ms Stocken beim Neuaufbau der
    `Table`.
  - `.draggable`/`Transferable` lädt bei internem Drag jede Remote-Datei
    sofort herunter (4 Dateien → über 80 s, Drag-Bild hängt). Mit einem von
    Hand gebauten `NSItemProvider` über `.itemProvider` klappt der interne
    Drag ohne Download in 0,3 s.
  - Remote-Datei in den Finder: SwiftUI gibt keinen Zugriff auf File
    Promises. Der Finder speicherte die interne JSON-Darstellung als Datei
    bzw. nahm den Drop gar nicht an.
  - Quick Look (`.quickLookPreview`) funktionierte lokal und remote.
- Web-Oberflächen (Tauri) und plattformübergreifende Toolkits wurden
  verworfen, weil sie nicht nativ sind.

**Brücke Swift ↔ Rust:** UniFFI (Mozilla). Erzeugt die Swift-Schnittstelle,
bildet `async` Rust als Swift-`async/await` ab, Ereignisse kommen über
Callback-Interfaces. Verworfen: `swift-bridge` (schwächere Async-Unterstützung),
handgeschriebene C-Schnittstelle (viel Pflegeaufwand).

## Architektur

```
me.rueegger.cargo/
├── core/            cargo-core   – reine Logik, keine UI-/Plattform-Bibliotheken
├── ffi/             cargo-ffi    – UniFFI-Schnittstelle für Swift (neu)
├── src/             cargo-app    – GNOME-App
└── macos/                        – Mac-App (Xcode-Projekt, Swift) (neu)
```

### 1. Warteschlange in den Kern (erster Schritt, vor jeder Mac-Oberfläche)

Heute liegen in der GTK-App und müssen in `cargo-core`:

- die Warteschlange (`src/transfer/queue.rs`): nächstes Element holen,
  Konfliktprüfung, Transfer ausführen, Status, „Richtlinie für die ganze
  Warteschlange“, Zusammenfassung am Ende
- das rekursive Aufklappen von Ordnern beim Einreihen
  (`src/window/transfers.rs`, `enqueue_items`), inklusive Anlegen der
  Zielordner
- das Einlesen lokaler Ordner (`src/file_panel.rs`, `load_directory`):
  Einträge mit Grösse, Datum, Rechten, Filter für versteckte Dateien. Die
  Mac-App braucht dasselbe; sonst würde es doppelt implementiert.

Schnittstelle (Richtung, Details beim Bau):

- Der Kern besitzt die Liste der Transfers mit stabilen IDs, Richtung,
  Pfaden, Status (wartend, aktiv, fertig, fehlgeschlagen, übersprungen),
  Fortschritt und Fehlermeldung.
- Die Oberfläche registriert einen **Beobachter** und bekommt Ereignisse:
  Element hinzugefügt, Status geändert, Fortschritt (gedrosselt, wie heute
  etwa alle 256 KB), Warteschlange leer mit Zusammenfassung (Anzahl Up-,
  Downloads, Fehler, zuletzt übertragene Datei – für die Benachrichtigung).
- Für Konflikte stellt der Kern eine **asynchrone Frage** an die Oberfläche
  und wartet auf die Antwort (`ConflictAction` + „für Warteschlange
  übernehmen“ oder Abbruch = Überspringen).
- Nach Abschluss eines Transfers meldet der Kern, welche Seite neu geladen
  werden soll.
- Die Ereignisse kommen auf einem Tokio-Thread an; jede Oberfläche wechselt
  selbst in ihren Haupt-Thread (GTK: `async-channel` + `glib`, Swift:
  `MainActor`).

Die Linux-App wird darauf umgestellt: Ihr `gio::ListStore` mit
`TransferItem`-Objekten spiegelt nur noch die Ereignisse; der Dialog,
das Neuladen der Listen und die Benachrichtigung bleiben in GTK. Prüfung:
alle bestehenden Tests, die Protokolltests und ein UI-Durchlauf in der VM
(Upload, Download, Ordner, Konflikt mit jeder Aktion, Abbruch) zeigen
unverändertes Verhalten.

### 2. `cargo-ffi` (UniFFI)

- Eigenes Crate im Workspace; `cargo-core` bleibt frei von UniFFI.
- Exportiert: Verbindungen (`ConnectionHandle`-Operationen als `async`),
  Site-Profile (laden, speichern, ändern, löschen), lokale Ordner einlesen,
  Warteschlange mit Beobachter und Konfliktfrage, `format_size`.
- Wird für `aarch64-apple-darwin` als statische Bibliothek gebaut und als
  XCFramework plus erzeugte Swift-Dateien in das Xcode-Projekt eingebunden.
  Ein Skript `scripts/mac-build-core.sh` erledigt das.
- Die Wächter-Prüfung in CI und `vm-test.sh` gilt weiterhin nur für
  `cargo-core`.

### 3. Mac-App (`macos/`)

- **Projekt:** Xcode-Projekt, erzeugt aus einer XcodeGen-Spezifikation
  (`macos/project.yml`), damit keine schwer lesbare `.pbxproj` im Repository
  gepflegt werden muss.
- **SwiftUI:**
  - ein einziges Fenster (`Window`-Szene) mit `NavigationSplitView`: Sidebar mit Verbindungen (`List`),
    Inhalt mit den zwei Dateilisten in einem `HSplitView`
  - Toolbar: Aufwärts/Zurück, versteckte Dateien, synchrone Navigation,
    Aktualisieren, Upload/Download
  - Site Manager als Sheet, Dialoge als `.alert`/Sheets
  - Warteschlange als Popover oder einklappbarer Bereich wie unter Linux
  - Einstellungen über `@AppStorage`/`UserDefaults` (Fenstergrösse,
    versteckte Dateien, synchrone Navigation, Sidebar sichtbar)
- **AppKit-Dateiliste (`NSTableView`)**, eine Klasse für beide Seiten:
  - Spalten Name (mit Icon), Grösse, Geändert, Rechte; sortierbar
  - Mehrfachauswahl, Doppelklick (Ordner öffnen bzw. Transfer wie Linux),
    Kontextmenü, Umbenennen im Dialog wie unter Linux
  - interner Drag zwischen den Listen über einen Cargo-eigenen
    Pasteboard-Typ (kein Download beim Ziehen)
  - **Finder → Cargo:** Drop von Datei-URLs lädt in den aktuellen
    Remote-Ordner hoch bzw. kopiert in den lokalen Ordner – über die
    Warteschlange
  - **Cargo → Finder:** `NSFilePromiseProvider`; die Datei wird erst beim
    Ablegen über die Warteschlange heruntergeladen. Ordner werden rekursiv
    übertragen.
  - **Quick Look:** Leertaste öffnet `QLPreviewPanel`; Remote-Dateien werden
    zuerst in einen temporären Cache geladen (mit Hinweis „Lade …“).
- **Schlüsselbund:** Security-Framework (`SecItem`), ein Eintrag pro
  Site-ID, Service `me.rueegger.cargo`. Gleiches Verhalten wie libsecret
  unter Linux (speichern, nachschlagen, beim Löschen der Verbindung
  entfernen). Passwörter nie in `sites.json`.
- **Profile:** `sites.json` unter `~/Library/Application Support/cargo/`
  (vom Kern über `dirs` bestimmt).
- **Benachrichtigung** am Ende der Warteschlange über
  `UserNotifications`; laufende Transfers verhindern App Nap und Beenden
  (`ProcessInfo` Activity, Rückfrage beim Beenden).
- **Übersetzungen:** String Catalog (`.xcstrings`) mit Deutsch und Englisch;
  Texte inhaltlich wie in `po/de.po` (Sie-Form).
- **Tastenkürzel** (Mac-Entsprechungen der Linux-Kürzel): ⌘Q Beenden,
  ⌘S Site Manager, ⌘R Aktualisieren (statt F5), ⇧⌘. versteckte Dateien
  (Finder-Konvention, statt Strg+H), ⌃⌘S Sidebar (statt F9), ⌘U Upload,
  ⌘D Download, ⌘? Tastenkürzel-Übersicht, Leertaste Vorschau.

### 4. Build, Release, CI

- `scripts/mac-build.sh` (auf dem Mac): Kern bauen, XCFramework erzeugen,
  `xcodegen`, `xcodebuild`, ad-hoc signieren, ZIP erstellen.
- `scripts/release.sh` setzt die Version zusätzlich in `macos/project.yml`
  (`CFBundleShortVersionString` = `X.Y`, Build-Nummer fortlaufend).
- GitHub Actions: neuer Job auf einem macOS-arm64-Runner – bei jedem Push/PR
  bauen und Swift-Tests ausführen; bei Tags `v*` das ZIP an das
  GitHub-Release hängen. Die Flatpak-Jobs bleiben unverändert.
- Doku: README (Installation auf dem Mac inkl. Öffnen-Anleitung),
  TECSTUFF, CLAUDE.md, Website `docs/index.html` um den Mac-Download
  ergänzen.

### 5. Tests

- Kern: Unit-Tests für Warteschlange (Konfliktfluss, Richtlinie, Abbruch,
  Fehler, rekursives Aufklappen, lokales Einlesen) mit einem Fake-Protokoll;
  bestehende Protokoll-Integrationstests bleiben.
- Swift: Unit-Tests für View-Models (Sortierung, Filter, Zustände der
  Sidebar), Schlüsselbund-Wrapper gegen einen Test-Service.
- Manuell bzw. per Bildschirmsteuerung: Checkliste für Finder-Drag (beide
  Richtungen, mehrere Dateien, Ordner), Quick Look, 10'000-Einträge-Ordner,
  Verbinden gegen echte Server (z. B. die Testserver der VM).

## Reihenfolge

1. Warteschlange, Ordner-Aufklappen und lokales Einlesen in `cargo-core`;
   Linux-App umstellen; unverändertes Verhalten nachweisen. Landet auf
   `release-51.0` und geht mit 51.0 raus.
2. Rust auf dem Mac einrichten; `cargo-ffi` mit UniFFI; Build-Skript.
3. Xcode-Projekt-Grundgerüst: Fenster, Sidebar, Site Manager, Schlüsselbund,
   Verbinden/Trennen.
4. Dateilisten (`NSTableView`): lokal/remote, Sortierung, versteckte Dateien,
   Navigation, synchrone Navigation.
5. Warteschlange-UI, Up-/Download, Konfliktdialog, Benachrichtigung,
   interner Drag.
6. Finder-Drag in beide Richtungen, Quick Look.
7. Umbenennen, Löschen, Rechte, Ordner anlegen; Tastenkürzel; Übersetzungen.
8. Paketierung, Release-Integration, CI, Doku. Erste „Alpha“ in einem
   späteren 51.x (nach 51.0).

## Entscheidungen von Samuel

- **Ein Fenster.** Verbindungen wechselt man über die Seitenleiste wie unter
  Linux. Die Mac-App nutzt eine einzelne `Window`-Szene; „Neues Fenster“
  (⌘N) gibt es nicht. Die Warteschlange im Kern ist trotzdem ein Objekt pro
  Verbindung statt eines globalen Zustands, das kostet nichts extra.
- **Schritt 1 geht in Release 51.0** (Branch `release-51.0`), nicht in ein
  eigenes Linux-Release. Die Mac-Alpha folgt in einem späteren 51.x.

## Festgelegte Details (Entscheidungen von Claude, zur Prüfung)

- **Finder → lokale Liste:** einfache Dateikopie wie im Finder
  (`FileManager`), nicht über die Warteschlange. Die Warteschlange bleibt bei
  Upload und Download über eine Verbindung; die Linux-App braucht keinen neuen
  Transfertyp. Bei bestehendem Ziel fragt ein Mac-üblicher Dialog
  (Ersetzen / Beide behalten / Abbrechen).
- **Cargo → Finder (File Promise):** normale Einträge der Warteschlange,
  sichtbar mit Fortschritt und in der Abschluss-Benachrichtigung gezählt. Sie
  werden **vorn eingereiht**, damit der Finder nicht hinter einer langen
  Warteschlange wartet. Den Konfliktdialog gibt es dort nicht: Der Finder hat
  das Ziel gewählt; existiert der Name, wird wie im Finder ein Suffix
  angehängt („Datei 2.txt“). Die „für die ganze Warteschlange“-Wahl wird
  davon nicht berührt.
- **Quick Look bei Remote-Dateien:** kein sichtbarer Eintrag in der
  Warteschlange, Download in einen temporären Cache über dieselbe
  Verbindung. Läuft gerade ein Transfer, wartet die Vorschau dahinter; der
  Hinweis „Lade …“ zeigt das an. Der Cache wird beim Beenden geleert.
- **Prüfung der Linux-App nach Schritt 1:** automatisiert wie bisher in der
  VM unter `xvfb` mit `xdotool` und Screenshots (Upload, Download, Ordner,
  jede Konfliktaktion, Abbruch) gegen die Testserver aus
  `scripts/vm-protocol-test.sh`; dazu neue Kern-Tests mit Fake-Protokoll.
- **GitHub-Release:** Der macOS-Job legt bei einem Tag `vX.Y` einen
  **Entwurf** des Releases an, falls keiner existiert (Text aus dem Changelog
  der Metainfo), und hängt das ZIP an. Veröffentlicht wird der Entwurf von
  Hand. Der Job braucht keine Secrets ausser `GITHUB_TOKEN` (`contents:
  write`) und keine Freigabe; er hängt nicht vom Flatpak-Publish ab.
- **CI-Toolchain:** Der macOS-Job nutzt das neueste Xcode des Runners
  (Mindestanforderung macOS-15-SDK). Tests des Schlüsselbund-Wrappers laufen
  nur lokal, nicht in CI.

## Dem Builder überlassen

- Genaue Form der UniFFI-Typen und des Beobachter-Interfaces.
- Ob die Warteschlange im Kern mit einem eigenen Tokio-Task oder einem
  Actor-Muster läuft, solange Ereignisse geordnet ankommen.
- Darstellung der Warteschlange auf dem Mac (Popover oder Bereich), solange
  sie dieselben Informationen und Steuerungen bietet wie unter Linux.
- Icons für Dateitypen (`NSWorkspace`-Icons sind naheliegend).
- Aufteilung der Swift-Dateien und Tests im Detail.
