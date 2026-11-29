# Transfer-Warteschlange im Kern – Implementierungsplan (Teil A)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Warteschlange, Ordner-Aufklappen beim Einreihen und das Einlesen lokaler Ordner wandern von der GTK-App nach `cargo-core`. Die Linux-App nutzt sie danach und verhält sich exakt wie vorher.

**Architecture:** `cargo-core` bekommt eine `TransferQueue` pro Verbindung. Sie arbeitet auf dem Tokio-Runtime des Kerns, meldet alles über ein `TransferObserver`-Trait und fragt bei Konflikten über ein asynchrones `ConflictResolver`-Trait. Die GTK-App spiegelt die Ereignisse über einen `async-channel` in ihren `gio::ListStore`. Dialog, Neuladen der Listen, Benachrichtigung und App-Hold bleiben in GTK.

**Tech Stack:** Rust 2021, tokio, async-channel, async-trait, gtk4-rs 0.11 / libadwaita 0.9. Gebaut und getestet in der Multipass-VM `cargo-dev`.

**Spec:** `docs/superpowers/specs/2026-11-28-macos-frontend-design.md`, Abschnitt „1. Warteschlange in den Kern“. Teil B (Mac-App) bekommt einen eigenen Plan, sobald dieser umgesetzt ist.

## Global Constraints

- `cargo-core` darf keine GTK-, GLib-, libsecret- oder gettext-Abhängigkeit bekommen. Prüfung: `cargo tree -p cargo-core -e normal --locked` ohne Treffer, läuft in `scripts/vm-test.sh` und CI.
- Keine neuen Crates ausser `async-trait` als Abhängigkeit von `cargo-app` (liegt bereits in `Cargo.lock`). Danach `scripts/vm-sources.sh`.
- Texte für Menschen (Status, Benachrichtigungen) bleiben in der App und laufen über gettext. Der Kern liefert nur Daten.
- Linux-Verhalten bleibt gleich: Reihenfolge der Abarbeitung, Konfliktdialog mit fünf Aktionen und „Apply to current queue“, Richtlinie gilt bis die Warteschlange leer ist, Neuladen der Zielliste nach jedem Transfer, Aufräumen abgeschlossener Einträge am Ende, Benachrichtigung „Transfer Complete“ mit denselben Texten, App bleibt während Transfers aktiv.
- Arbeiten auf Branch `release-51.0`, Teil von Release 51.0.
- Builds und Tests nur in der VM (`scripts/vm-*.sh`); auf dem Mac gibt es kein Rust.
- Keine Hinweise auf KI in Commits.

## Review Focus

1. **Verbindung bricht während der Warteschlange ab:** Jeder restliche Eintrag wird `Failed` mit Fehlermeldung, `queue_drained` kommt, nichts bleibt auf „aktiv“ hängen. → Test `failures_do_not_stop_the_queue` in Task 4.
2. **Einreihen während die Warteschlange läuft:** Neue Einträge werden im selben Durchlauf abgearbeitet, es startet kein zweiter Worker, Reihenfolge bleibt. → Test `enqueue_while_running_appends` in Task 4.
3. **Konfliktdialog geschlossen statt beantwortet** (`None`): Eintrag `Skipped`, Rest läuft weiter. → Test `dismissed_conflict_skips` in Task 4.
4. **Gemerkte Richtlinie endet mit der Warteschlange:** Nach `queue_drained` fragt die nächste Runde wieder. → Test `policy_resets_after_drain` in Task 4.
5. **Download in nicht existierenden lokalen Ordner** (einzelne Datei, kein Ordner-Aufklappen): `Failed` mit Meldung, kein Panic. → Test `download_into_missing_dir_fails` in Task 4.

---

## Dateien

| Datei | Aufgabe |
|---|---|
| `core/src/testing.rs` (neu, `#[cfg(test)]`) | `MemoryProtocol`: Fake-Server im Speicher für Kern-Tests |
| `core/src/connection.rs` | `ConnectionHandle::from_protocol`, `pub(crate) fn runtime()` |
| `core/src/local.rs` (neu) | Lokale Ordner einlesen |
| `core/src/transfer/mod.rs` | bleibt Konfliktlogik; neue Untermodule einbinden, `ConflictResolution` aufnehmen |
| `core/src/transfer/model.rs` (neu) | IDs, Richtung, Status, Request, Info, Summary |
| `core/src/transfer/expand.rs` (neu) | Auswahl → Einzeltransfers (rekursiv) |
| `core/src/transfer/queue.rs` (neu) | `TransferQueue`, `TransferObserver`, `ConflictResolver` |
| `src/file_panel.rs` | lokales Einlesen über den Kern |
| `src/window/transfers.rs` | Einreihen über `expand` + Kern-Queue |
| `src/transfer/queue.rs` | wird zur GTK-Brücke `GtkTransferQueue` |
| `src/transfer/item.rs` | Property `transfer-id`, Konstanten ↔ Kern-Enums |
| `src/dialogs/overwrite_dialog.rs` | `ConflictResolution` aus dem Kern |
| `src/window/connection.rs`, `src/window/mod.rs` | Kern-Queue pro Verbindung anhängen/lösen |
| `TECSTUFF.md`, `CLAUDE.md` | Doku |

---

### Task 1: Fake-Server und `ConnectionHandle::from_protocol`

**Files:**
- Create: `core/src/testing.rs`
- Modify: `core/src/connection.rs`, `core/src/lib.rs`

**Interfaces:**
- Produces:
  - `impl ConnectionHandle { pub fn from_protocol(protocol: Box<dyn Protocol>, host_label: String, initial_dir: String) -> Self }` – baut einen Handle um ein bereits verbundenes Protokoll (für Tests und spätere Frontends).
  - `pub(crate) fn runtime() -> &'static tokio::runtime::Runtime` (bisher privates `tokio_runtime`).
  - `#[cfg(test)] pub(crate) struct MemoryProtocol` mit `fn new() -> Self`, `fn with_file(self, path: &str, data: &[u8], mtime: i64) -> Self`, `fn with_dir(self, path: &str) -> Self`, `fn file(&self, path: &str) -> Option<Vec<u8>>` (geteilter Zustand über `Arc<Mutex<…>>`, damit der Test nach dem Verschieben in den Handle noch lesen kann: `fn handle(&self) -> MemoryProtocol` als Klon desselben Zustands), `fn set_offline(&self, offline: bool)` (alle Operationen liefern dann `ProtocolError::ConnectionFailed`).
  - `MemoryProtocol` implementiert `Protocol` vollständig: `get_current_dir` = `"/"`, `list_dir` mit Grösse und `modified`, `upload` liest die lokale Datei und meldet Fortschritt einmal am Ende, `download` schreibt die lokale Datei (Fehler, wenn der Elternordner fehlt), `mkdir`, `rename`, `delete`, `delete_dir`, `chmod` (speichert Modus, `list_dir` liefert ihn oktal).

- [ ] **Step 1: Test schreiben** in `core/src/testing.rs`:

```rust
#[test]
fn memory_protocol_roundtrip_through_handle() {
    let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"hello", 100);
    let conn = ConnectionHandle::from_protocol(Box::new(server.handle()), "t@mem".into(), "/".into());
    let rt = crate::connection::runtime();
    let entries = rt.block_on(conn.list_dir("/srv")).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!((entries[0].name.as_str(), entries[0].size, entries[0].modified), ("a.txt", 5, Some(100)));

    let dir = std::env::temp_dir().join(format!("cargo-mem-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    rt.block_on(conn.download("/srv/a.txt", &dir.join("a.txt"), None)).unwrap();
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hello");

    rt.block_on(conn.upload(&dir.join("a.txt"), "/srv/b.txt", None)).unwrap();
    assert_eq!(server.file("/srv/b.txt").as_deref(), Some(&b"hello"[..]));

    server.set_offline(true);
    assert!(rt.block_on(conn.list_dir("/srv")).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 2: Fehlschlag prüfen** – `multipass exec cargo-dev -- bash -lc 'cd ~/cargo && cargo test -p cargo-core memory_protocol'` → Kompilierfehler (`from_protocol`, `MemoryProtocol` fehlen).
- [ ] **Step 3: Implementieren** – `from_protocol` legt wie `connect` den `Arc<TokioMutex<…>>` an; `runtime()` ist das bisherige `tokio_runtime()`. `MemoryProtocol` mit `BTreeMap<String, Node>` (Pfad → Datei oder Ordner) hinter `Arc<std::sync::Mutex<…>>`. In `lib.rs`: `#[cfg(test)] mod testing;`.
- [ ] **Step 4: Test grün** – gleicher Befehl → PASS.
- [ ] **Step 5: Commit** – `git add core/src && git commit -m "test(core): add in-memory protocol and ConnectionHandle::from_protocol"`

---

### Task 2: Lokale Ordner im Kern einlesen

**Files:**
- Create: `core/src/local.rs`
- Modify: `core/src/lib.rs`, `src/file_panel.rs:551-608` (`load_directory`), `src/file_panel.rs:672-686` (`format_permissions` entfällt)

**Interfaces:**
- Produces: `pub fn list_dir(path: &Path, show_hidden: bool) -> std::io::Result<Vec<RemoteEntry>>` in `cargo_core::local`. Felder wie heute in `load_directory`: `size` = `metadata.len()`, `modified` = Unix-Sekunden, `permissions` = `format!("{:o}", mode & 0o7777)` unter Unix, sonst `None`; `owner: None`. Versteckt = Name beginnt mit `.`. Einträge, deren Metadaten nicht lesbar sind, erscheinen mit `size 0`, `modified None`, `is_dir false` (wie heute). Keine Sortierung (die Liste sortiert selbst).

- [ ] **Step 1: Test schreiben** in `core/src/local.rs`:

```rust
#[test]
fn lists_files_dirs_and_hides_dotfiles() {
    let dir = std::env::temp_dir().join(format!("cargo-local-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a.txt"), b"12345").unwrap();
    std::fs::write(dir.join(".hidden"), b"x").unwrap();

    let mut visible: Vec<(String, bool)> = list_dir(&dir, false).unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
    visible.sort();
    assert_eq!(visible, vec![("a.txt".to_string(), false), ("sub".to_string(), true)]);
    assert_eq!(list_dir(&dir, true).unwrap().len(), 3);
    let a = list_dir(&dir, false).unwrap().into_iter().find(|e| e.name == "a.txt").unwrap();
    assert!(a.modified.is_some());
    #[cfg(unix)]
    assert_eq!(a.permissions.as_deref().map(|p| p.len() >= 3), Some(true));
    assert!(list_dir(&dir.join("missing"), false).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}
```

- [ ] **Step 2: Fehlschlag prüfen** – `cargo test -p cargo-core lists_files` (in der VM) → Kompilierfehler.
- [ ] **Step 3: Implementieren** `list_dir`; `pub mod local;` in `lib.rs`.
- [ ] **Step 4: App umstellen** – `load_directory` ruft `cargo_core::local::list_dir(path, show_hidden)` und baut aus jedem Eintrag `FileItem::new(&e.name, e.is_dir, e.size, e.modified.unwrap_or(0), e.permissions.as_deref().unwrap_or(""))`. Fehlerzweig unverändert (`"Error: %s"`). `format_permissions` löschen.
- [ ] **Step 5: Prüfen** – `scripts/vm-test.sh` → alle Tests grün, Meson-Build ohne Warnung zu `format_permissions`.
- [ ] **Step 6: Commit** – `git commit -am "refactor: read local directories through cargo-core"` (plus `git add core/src/local.rs`).

---

### Task 3: Transfer-Modell und Ordner-Aufklappen

**Files:**
- Create: `core/src/transfer/model.rs`, `core/src/transfer/expand.rs`
- Modify: `core/src/transfer/mod.rs`, `src/window/transfers.rs:150-264` (`enqueue_items`)

**Interfaces:**
- Consumes: `ConnectionHandle::{mkdir, list_dir}`, `MemoryProtocol` (Task 1).
- Produces (in `cargo_core::transfer`, re-exportiert aus `mod.rs`):
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)] pub struct TransferId(pub u64);`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Direction { Upload, Download }`
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub enum Status { Queued, Active, Completed, Failed, Skipped }`
  - `#[derive(Debug, Clone)] pub struct Selection { pub name: String, pub is_dir: bool }`
  - `#[derive(Debug, Clone, PartialEq)] pub struct TransferRequest { pub filename: String, pub local_path: PathBuf, pub remote_path: String, pub direction: Direction }`
  - `#[derive(Debug, Clone)] pub struct ConflictResolution { pub action: ConflictAction, pub apply_to_queue: bool }` (zieht aus `src/dialogs/overwrite_dialog.rs` um; der Dialog re-exportiert ihn wie `ConflictAction`)
  - `pub fn join_remote(dir: &str, name: &str) -> String` – `"/a/" + "b"` → `"/a/b"`, `"/a" + "b"` → `"/a/b"` (heutige Inline-Logik).
  - `pub async fn expand(conn: &ConnectionHandle, selection: &[Selection], local_dir: &Path, remote_dir: &str, direction: Direction) -> Vec<TransferRequest>` – exakt das heutige Verhalten von `enqueue_items`: Dateien direkt; Ordner beim Upload: Remote-Ordner per `mkdir` anlegen (Fehler ignorieren), lokal rekursiv lesen; beim Download: lokale Ordner mit `create_dir_all` anlegen (Fehler ignorieren), remote rekursiv per `list_dir`. Nicht lesbare Ordner werden übersprungen. Reihenfolge wie heute (Tiefensuche über einen Stack).

- [ ] **Step 1: Tests schreiben** in `core/src/transfer/expand.rs`:

```rust
#[test]
fn join_remote_handles_trailing_slash() {
    assert_eq!(join_remote("/a/", "b"), "/a/b");
    assert_eq!(join_remote("/a", "b"), "/a/b");
    assert_eq!(join_remote("/", "b"), "/b");
}

#[test]
fn upload_expands_folders_and_creates_remote_dirs() {
    // local: <tmp>/proj/{x.txt, sub/y.txt}; selection: proj (dir) + top.txt (file)
    // expect requests for top.txt, proj/x.txt, proj/sub/y.txt with remote paths under "/srv"
    // and server dirs "/srv/proj" and "/srv/proj/sub" existing afterwards
}

#[test]
fn download_expands_remote_folders_and_creates_local_dirs() {
    // server: /srv/proj/{x.txt, sub/y.txt}; selection: proj (dir)
    // expect 2 requests with local paths <tmp>/proj/x.txt and <tmp>/proj/sub/y.txt,
    // and <tmp>/proj/sub exists as a directory afterwards
}
```

Die zwei letzten Tests prüfen die Menge der `(filename, local_path, remote_path, direction)` (Reihenfolge-unabhängig per Sortierung) und die angelegten Ordner.

- [ ] **Step 2: Fehlschlag prüfen** – `cargo test -p cargo-core expand` → Kompilierfehler.
- [ ] **Step 3: Implementieren** `model.rs` und `expand.rs`; `pub mod model; pub mod expand; pub use model::*; pub use expand::{expand, join_remote};` in `transfer/mod.rs`; `ConflictResolution` nach `model.rs`.
- [ ] **Step 4: Tests grün** – gleicher Befehl → PASS.
- [ ] **Step 5: App vorbereiten** – `enqueue_items` ersetzt die Schleife durch `cargo_core::transfer::expand(&conn, &selection, &local_dir, &remote_dir, direction).await` (Abbildung `TransferDirection` → `Direction`); der Rest der Funktion bleibt vorerst (baut `TransferItem`s aus den Requests). `overwrite_dialog.rs` re-exportiert `ConflictResolution` aus dem Kern statt ihn zu definieren.
- [ ] **Step 6: Prüfen** – `scripts/vm-test.sh` grün.
- [ ] **Step 7: Commit** – `git add core/src/transfer src && git commit -m "refactor: expand transfer selections in cargo-core"`

---

### Task 4: `TransferQueue` im Kern

**Files:**
- Create: `core/src/transfer/queue.rs`
- Modify: `core/src/transfer/mod.rs`

**Interfaces:**
- Consumes: Task 1 (`runtime()`, `MemoryProtocol`), Task 3 (Modell), `should_transfer`, `local_file_info`, `remote_file_exists` (bestehend).
- Produces:

```rust
#[derive(Debug, Clone)]
pub struct TransferInfo { pub id: TransferId, pub request: TransferRequest, pub status: Status }

#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueueSummary {
    pub uploads_completed: u32,
    pub downloads_completed: u32,
    pub failed: u32,
    pub last_completed: Option<(String, Direction)>, // Dateiname + Richtung des zuletzt fertigen
}

pub trait TransferObserver: Send + Sync {
    fn item_added(&self, info: TransferInfo);
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>);
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>);
    fn queue_drained(&self, summary: QueueSummary);
}

#[async_trait::async_trait]
pub trait ConflictResolver: Send + Sync {
    /// None = Dialog geschlossen → Skip, Richtlinie nicht merken.
    async fn resolve(&self, filename: &str) -> Option<ConflictResolution>;
}

pub struct TransferQueue { /* privat */ }
impl TransferQueue {
    pub fn new(conn: Arc<ConnectionHandle>, observer: Arc<dyn TransferObserver>, resolver: Arc<dyn ConflictResolver>) -> Arc<Self>;
    /// Hängt an, meldet item_added je Eintrag (in dieser Reihenfolge) und startet den Worker, falls keiner läuft.
    pub fn enqueue(self: &Arc<Self>, requests: Vec<TransferRequest>) -> Vec<TransferId>;
    /// Entfernt Completed/Failed/Skipped und gibt deren IDs zurück.
    pub fn clear_finished(&self) -> Vec<TransferId>;
    pub fn is_running(&self) -> bool;
}
```

Verhalten (aus `src/transfer/queue.rs` übernommen):
- Ein Worker auf `runtime()`, nimmt jeweils den ersten `Queued`-Eintrag, setzt `Active`.
- Konfliktprüfung wie heute: Upload → `list_dir` des Remote-Elternordners + `remote_file_exists`; Download → `local_file_info` des Ziels, falls Datei existiert. Bei Konflikt gemerkte Richtlinie nehmen, sonst `resolver.resolve(filename)`; `apply_to_queue` merkt die Aktion. Danach `should_transfer` mit Quell-/Ziel-Metadaten (Quelle bei Download über erneutes `list_dir`, wie heute). `false` → `Skipped`. Bei `Rename` wird der neue Zielpfad benutzt.
- Fortschritt: eigener `async_channel` an das Protokoll, weitergereicht an `observer.progress`.
- Ergebnis: `Completed` (Fortschritt 1.0 setzt die App) oder `Failed` mit `e.to_string()`.
- Keine `Queued` mehr → `queue_drained(summary)` über alle `Completed`/`Failed` seit dem letzten Aufräumen, dann gemerkte Richtlinie zurücksetzen, Worker endet. Aufräumen macht die App über `clear_finished` (wie heute direkt nach der Benachrichtigung).

- [ ] **Step 1: Tests schreiben** in `core/src/transfer/queue.rs` mit einem `RecordingObserver` (sammelt Ereignisse in `Mutex<Vec<Event>>` und meldet `queue_drained` über einen `std::sync::mpsc`-Kanal zum Warten) und einem `ScriptedResolver` (gibt vorgegebene Antworten der Reihe nach zurück, zählt Aufrufe):

```rust
#[test] fn processes_in_order_and_reports_summary()      // 2 Uploads + 1 Download → Reihenfolge der Active-Status = Reihenfolge des Einreihens; Summary {uploads_completed: 2, downloads_completed: 1, failed: 0, last_completed: Some((name des Downloads, Download))}
#[test] fn conflict_actions_follow_should_transfer()    // pro ConflictAction ein Lauf gegen existierende Remote-Datei: Overwrite→Completed + Inhalt neu; Skip→Skipped + Inhalt alt; Rename→Completed + "/srv/a (1).txt" existiert; OverwriteIfSizeDiffers bei gleicher Grösse→Skipped; OverwriteIfNewer gegen Server-Datei mit `mtime` in der Zukunft (z. B. Jahr 2100)→Skipped
#[test] fn apply_to_queue_asks_once()                     // 3 Konflikte, erste Antwort apply_to_queue=true → Resolver genau 1× aufgerufen
#[test] fn dismissed_conflict_skips()                     // Resolver liefert None → Skipped, nächster Eintrag Completed
#[test] fn policy_resets_after_drain()                    // Runde 1 mit apply_to_queue, warten auf drained, Runde 2 mit Konflikt → Resolver erneut aufgerufen
#[test] fn failures_do_not_stop_the_queue()               // set_offline(true) nach dem Einreihen von 3 Einträgen → alle Failed mit nicht-leerer Meldung, drained mit failed=3
#[test] fn enqueue_while_running_appends()                // während Eintrag 1 läuft (Resolver blockiert bis freigegeben) 2 weitere einreihen → alle 3 Completed, genau ein drained
#[test] fn download_into_missing_dir_fails()              // Request mit local_path in nicht existierendem Ordner → Failed, Summary.failed = 1
#[test] fn clear_finished_removes_done_items()            // nach drained: clear_finished liefert alle 3 IDs, zweiter Aufruf leer
```

- [ ] **Step 2: Fehlschlag prüfen** – `cargo test -p cargo-core transfer::queue` → Kompilierfehler.
- [ ] **Step 3: Implementieren** `TransferQueue` (Zustand: `Mutex<Vec<(TransferInfo, Option<String>)>>`, `AtomicBool` running, `Mutex<Option<ConflictAction>>` policy, `AtomicU64` nächste ID). Worker per `runtime().spawn`. Ereignisse eines Eintrags in fester Reihenfolge: `item_added` → `status_changed(Active)` → `progress`* → `status_changed(Completed|Failed|Skipped)`.
- [ ] **Step 4: Tests grün** – `cargo test -p cargo-core` → alle grün, auch die bestehenden.
- [ ] **Step 5: Commit** – `git add core/src/transfer && git commit -m "feat(core): add transfer queue with observer and conflict resolver"`

---

### Task 5: GTK-App auf die Kern-Warteschlange umstellen

**Files:**
- Modify: `src/transfer/queue.rs` (wird `GtkTransferQueue`), `src/transfer/item.rs`, `src/window/transfers.rs`, `src/window/connection.rs`, `src/window/mod.rs`, `src/file_panel.rs` (`Rc` → `Arc`), `src/window/progress_indicator.rs` (nur falls Methodennamen sich ändern), `Cargo.toml` (`async-trait = "0.1"`)

**Interfaces:**
- Consumes: Task 3 und 4.
- Produces (App-intern):
  - `TransferItem` bekommt Property `transfer-id: u64` und `fn new(id: TransferId, request: &TransferRequest) -> Self`; die `DIRECTION_*`/`STATUS_*`-Konstanten bleiben für die bestehenden Bindungen, Abbildung über `fn status_from(Status) -> u32`.
  - `pub struct GtkTransferQueue` (lebt wie heute ein Mal im Fenster, `Rc`):
    - `fn new(window: &CargoWindow) -> Rc<Self>` – hält `gio::ListStore<TransferItem>` und `HashMap<TransferId, TransferItem>`.
    - `fn store(&self) -> &gio::ListStore`, `fn has_items(&self) -> bool`, `fn clear_completed(&self)` (ruft `core.clear_finished()` und entfernt die IDs aus Store und Map).
    - `fn attach(self: &Rc<Self>, conn: Arc<ConnectionHandle>)` – baut die Kern-Queue für diese Verbindung; `fn detach(&self)` beim Trennen.
  - Die App hält die Verbindung künftig als `Arc<ConnectionHandle>` statt `Rc` (`ConnectionHandle` ist `Send + Sync`): `CargoWindow::get_connection`, `FilePanel::set_remote_mode`, `PanelMode::Remote` und `window/connection.rs` entsprechend ändern.
    - `fn enqueue(&self, requests: Vec<TransferRequest>)`.
  - Observer und Resolver der App senden `enum QueueEvent { Added(TransferInfo), Status(TransferId, Status, Option<String>), Progress(TransferId, u64, Option<u64>), Drained(QueueSummary), Conflict(String, async_channel::Sender<Option<ConflictResolution>>) }` über einen unbeschränkten `async_channel`; eine `glib::spawn_future_local`-Schleife im Fenster verarbeitet sie.
- Abbildung des heutigen Verhaltens in der Schleife:
  - `Added` → `TransferItem` anlegen, in Store und Map; beim ersten Eintrag einer Runde `gio::Application::hold()` merken (bisher `start_processing`).
  - `Status` → Status/Fehler setzen; bei `Completed` Fortschritt 1.0; bei `Completed` oder `Failed` Zielliste neu laden (Upload → rechte, Download → linke Liste).
  - `Progress` → Bytes, Gesamtgrösse, Anteil setzen (ersetzt den 100-ms-Timer; Werte kommen gedrosselt vom Protokoll).
  - `Conflict` → `dialogs::show_overwrite_dialog(&window, &filename).await`, Ergebnis zurücksenden.
  - `Drained` → Benachrichtigung aus `QueueSummary` mit exakt den bisherigen gettext-Texten und Fallunterscheidungen aus `send_completion_notification`, dann `clear_completed()`, Hold freigeben.
- `enqueue_items` ruft `expand` und dann `transfer_queue.enqueue(requests)`; Aufdecken des Transferbereichs wie heute.

- [ ] **Step 1: Umbauen** gemäss Interfaces; alter Code in `src/transfer/queue.rs` (`process_next`, Timer, Konfliktprüfung) entfällt.
- [ ] **Step 2: Bauen und Tests** – `scripts/vm-test.sh` → grün, keine neuen Warnungen; `scripts/vm-sources.sh` (Lockfile unverändert ausser ggf. `async-trait` für `cargo-app`).
- [ ] **Step 3: UI-Prüfung in der VM** (Flatpak nicht nötig, Meson-Build reicht; `dbus-run-session -- xvfb-run -a`, `xdotool`, Screenshots, Testserver aus `scripts/vm-protocol-test.sh`, SFTP-Verbindung per Agent). Für jeden Fall Screenshot und Dateistand auf dem Server prüfen:
  1. Upload einer Datei → `Completed`, rechte Liste zeigt sie, Benachrichtigung „'x' successfully uploaded“ wird gesendet (im Log der App), Eintrag verschwindet aus der Warteschlange.
  2. Upload eines Ordners mit Unterordner → alle Dateien und Ordner auf dem Server.
  3. Download eines Ordners → lokal vollständig.
  4. Erneuter Upload derselben Datei → Dialog erscheint; nacheinander Overwrite, Skip, Rename (Server hat danach `x (1).txt`), Cancel (= Skip).
  5. Drei Konflikte mit „Apply to current queue“ → Dialog genau einmal.
  6. Während eines grossen Uploads die Verbindung auf dem Server sperren (`sudo systemctl stop ssh`) → Eintrag `Failed: …`, Warteschlange hängt nicht; danach `sudo systemctl start ssh`.
- [ ] **Step 4: Commit** – `git add -A && git commit -m "refactor: drive the GTK transfer queue from cargo-core"`

---

### Task 6: Doku und Abschluss

**Files:**
- Modify: `TECSTUFF.md` (Abschnitt „Workspace: Core and GNOME App“: Warteschlange und lokales Einlesen sind jetzt im Kern, der Satz „Not yet in the core …“ entfällt; Dateibaum um `local.rs`, `transfer/{model,expand,queue}.rs`), `CLAUDE.md` (Zeile „Still GTK-bound in the app“ anpassen: nur noch Keyring und UI), `core/src/lib.rs` (Modulübersicht in der Doku um `local` und die Warteschlange ergänzen)

- [ ] **Step 1: Doku anpassen** wie oben.
- [ ] **Step 2: Gesamtprüfung** – `scripts/vm-test.sh`, `scripts/vm-protocol-test.sh`, `scripts/vm-flatpak.sh` → alle grün; Flatpak startet unter `xvfb` und verbindet per Sidebar (wie bisherige Prüfungen).
- [ ] **Step 3: Commit** – `git commit -am "docs: describe the transfer queue in cargo-core"`
