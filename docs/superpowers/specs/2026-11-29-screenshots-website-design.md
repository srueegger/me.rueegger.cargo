# Neue Screenshots und Website für Linux und macOS

## Absicht
Die Website (GitHub Pages aus `main:/docs`) und das README zeigen noch die
alte Linux-Oberfläche und erklären die Mac-App kaum. Beide Apps sollen
gleichwertig gezeigt werden, mit aktuellen Bildern in hellem und dunklem
Modus. App-Stores (GNOME Software, Flathub-Ansicht) zeigen heute gar keine
Bilder, weil die Metainfo keine Screenshots enthält; das wird gleich mit
behoben.

## Ziele
- Umschalter „Linux | macOS“ oben auf der Seite. Er wählt beim ersten Besuch
  das System des Besuchers (macOS → macOS, sonst Linux) und tauscht
  Hero-Bild, Bildergalerie, Installationsanleitung und
  Plattform-Besonderheiten.
- Jeder Screenshot als **Vergleichsregler**: hell und dunkel übereinander,
  ein ziehbarer Griff zeigt links hell, rechts dunkel. Auch per Tastatur
  bedienbar (Pfeiltasten) und mit Touch.
- macOS-Teil erklärt: Alpha-Status, Apple Silicon und macOS 15+, Download
  von den GitHub-Releases, Öffnen der unsignierten App (Systemeinstellungen
  → „Trotzdem öffnen“ oder `xattr`), Schlüsselbund- und
  Lokales-Netzwerk-Hinweis, die Mac-Extras Finder-Drag-and-Drop und
  Quick Look.
- Neue Screenshots beider Apps, je hell und dunkel:
  - Übersicht: verbunden, beide Listen gefüllt, Übertragungsliste sichtbar
  - Site Manager
  - Konfliktdialog
  - nur macOS zusätzlich: Quick Look
- Metainfo bekommt `<screenshots>` (Linux, hell, mit Bildunterschrift).
- README zeigt die neuen Bilder beider Plattformen.

## Nicht-Ziele
- Kein neues Seitendesign: Farben, Schrift, Aufbau und DE/EN-Umschaltung
  der heutigen Seite bleiben; neu sind Umschalter, Regler und Mac-Inhalte.
- Keine Build-Werkzeuge für die Seite; sie bleibt eine einzelne HTML-Datei
  ohne Abhängigkeiten.

## Anti-Ziele
- Persönliche Daten in Bildern (echte Server, Namen, Pfade).
- Ein Regler, der ohne Maus nicht bedienbar ist.

## Vorgehen (Ansatz A, vom Nutzer gewählt)
Verworfen: eine durchgehende Seite mit Mac-Abschnitt am Ende (Mac-Nutzer
müssten weit scrollen).

### Screenshots
- Testdaten: neutrale Site-Namen („Example Server“, „Backup FTP“), erfundene
  Dateien und Ordner, Server in der VM. Oberfläche englisch.
- Linux: in der VM unter `xvfb`, Fenster 1200×750, Dunkelmodus über
  `ADW_DEBUG_COLOR_SCHEME=prefer-dark`.
- macOS: Fensteraufnahme der App (ohne den Bildschirm zu übernehmen), gleiche
  Grösse; Dunkelmodus über ein Startargument der App, nicht über die
  Systemeinstellung. Profile über `CARGO_SITES_PATH`, damit die echte
  `sites.json` unberührt bleibt.
- Ablage nur noch in `docs/screenshots/` mit Namen
  `<plattform>-<ansicht>-<light|dark>.png`; das alte `screenshots/` im
  Projektstamm entfällt, das README verweist auf `docs/screenshots/`.
- Metainfo-URLs zeigen auf `raw.githubusercontent.com/…/main/docs/screenshots/`
  (gelten ab dem Merge nach `main`).

### Website
- Umschalter als zwei Knöpfe mit `aria-pressed`; Wahl in `localStorage`.
- Vergleichsregler: zwei gestapelte Bilder, das dunkle per `clip-path`
  beschnitten, Steuerung über ein unsichtbares `<input type="range">` (bringt
  Tastatur und Screenreader mit).
- DE (du-Form) und EN für alle neuen Texte.

## Dem Umsetzenden überlassen
Genaue Bildausschnitte, Reihenfolge der Galerie, Formulierungen im Rahmen
der bestehenden Seite.

## Hinweis
Die Seite ist erst nach dem Merge von `release-51.0` nach `main` online.
