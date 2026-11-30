// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Sequential transfer queue for one connection.
//!
//! Transfers run one after another on the core's tokio runtime. Everything
//! the frontend shows arrives through [`TransferObserver`] (called from a
//! tokio thread; frontends hop to their main thread themselves). When a
//! destination exists, the queue asks the frontend through
//! [`ConflictResolver`] unless an answer was remembered for the current
//! round. A round ends when no queued item is left: then
//! [`TransferObserver::queue_drained`] fires and the remembered answer is
//! forgotten.
//!
//! Transfers and their conflict checks run over a connection of the queue's
//! own, so the browse connection stays free for listings. The queue opens it
//! on the first transfer and closes it [`IDLE_DISCONNECT`] after a round
//! ended without a new one starting.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::connection::{runtime, ConnectionHandle};
use crate::protocol::{ProtocolError, TransferControl, TransferProgress};
use crate::transfer::{
    local_file_info, remote_file_exists, should_transfer, ConflictAction, ConflictResolution,
    Direction, Status, TransferId, TransferRequest,
};

#[derive(Debug, Clone)]
pub struct TransferInfo {
    pub id: TransferId,
    pub request: TransferRequest,
    pub status: Status,
}

/// What a finished round achieved, for the frontend's notification.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct QueueSummary {
    pub uploads_completed: u32,
    pub downloads_completed: u32,
    pub failed: u32,
    /// File name and direction of the last completed transfer.
    pub last_completed: Option<(String, Direction)>,
}

/// Receives everything the queue does.
///
/// Callbacks run on a tokio thread, some of them while the queue's internal
/// lock is held (that is what keeps the order of events fixed). They must
/// return quickly and must not call back into the queue; forward the event
/// to the frontend's own thread instead.
pub trait TransferObserver: Send + Sync {
    fn item_added(&self, info: TransferInfo);
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>);
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>);
    /// No queued item is left. `summary` covers only this round.
    fn queue_drained(&self, summary: QueueSummary);
}

#[async_trait::async_trait]
pub trait ConflictResolver: Send + Sync {
    /// Ask what to do with an existing destination. `None` (dialog closed)
    /// skips the file and is not remembered.
    async fn resolve(&self, filename: &str) -> Option<ConflictResolution>;
}

#[derive(Default)]
struct State {
    items: Vec<TransferInfo>,
    running: bool,
    policy: Option<ConflictAction>,
    /// Results of the current round.
    round: QueueSummary,
    /// Closes the transfer connection after a round; a new round aborts it.
    idle_timer: Option<tokio::task::AbortHandle>,
}

/// Process-wide, so ids stay unique when a frontend mirrors several queues
/// (e.g. a finishing queue of a closed connection next to a new one).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// How long the transfer connection stays open after a round. Many servers
/// drop idle connections; closing it first avoids a dead one.
pub const IDLE_DISCONNECT: Duration = Duration::from_secs(60);

pub struct TransferQueue {
    /// The browse connection the queue belongs to.
    conn: Arc<ConnectionHandle>,
    /// The queue's own connection, opened from `conn` on demand.
    transfer_conn: tokio::sync::Mutex<Option<Arc<ConnectionHandle>>>,
    /// A transfer over the current transfer connection failed for a reason
    /// that may be a dead connection: check it before the next use.
    transfer_suspect: AtomicBool,
    observer: Arc<dyn TransferObserver>,
    resolver: Arc<dyn ConflictResolver>,
    state: Mutex<State>,
    /// Where the queue's tasks run: the runtime it was created on, else the
    /// core's own.
    rt: tokio::runtime::Handle,
}

impl TransferQueue {
    pub fn new(
        conn: Arc<ConnectionHandle>,
        observer: Arc<dyn TransferObserver>,
        resolver: Arc<dyn ConflictResolver>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            transfer_conn: tokio::sync::Mutex::new(None),
            transfer_suspect: AtomicBool::new(false),
            observer,
            resolver,
            state: Mutex::new(State::default()),
            rt: tokio::runtime::Handle::try_current().unwrap_or_else(|_| runtime().handle().clone()),
        })
    }

    /// The browse connection this queue belongs to. Transfers run over a
    /// connection of their own, opened from it.
    pub fn connection(&self) -> &Arc<ConnectionHandle> {
        &self.conn
    }

    /// Append `requests` and start working if idle.
    pub fn enqueue(self: &Arc<Self>, requests: Vec<TransferRequest>) -> Vec<TransferId> {
        self.enqueue_at(requests, false)
    }

    /// Like `enqueue`, but the new items go before the first waiting
    /// (`Queued`) item, in the given order. Items already running or finished
    /// keep their place; without waiting items this equals `enqueue`.
    pub fn enqueue_front(self: &Arc<Self>, requests: Vec<TransferRequest>) -> Vec<TransferId> {
        self.enqueue_at(requests, true)
    }

    fn enqueue_at(self: &Arc<Self>, requests: Vec<TransferRequest>, front: bool) -> Vec<TransferId> {
        let mut ids = Vec::with_capacity(requests.len());
        let start = {
            let mut state = self.state.lock().unwrap();
            let mut at = if front {
                state.items.iter().position(|i| i.status == Status::Queued)
            } else {
                None
            }
            .unwrap_or(state.items.len());
            for request in requests {
                let info = TransferInfo {
                    id: TransferId(NEXT_ID.fetch_add(1, Ordering::SeqCst)),
                    request,
                    status: Status::Queued,
                };
                ids.push(info.id);
                state.items.insert(at, info.clone());
                at += 1;
                self.observer.item_added(info);
            }
            let start = !state.running && !ids.is_empty();
            if start {
                state.running = true;
                if let Some(timer) = state.idle_timer.take() {
                    timer.abort();
                }
            }
            start
        };
        if start {
            let queue = self.clone();
            self.rt.spawn(async move { queue.run().await });
        }
        ids
    }

    /// Remove completed, failed and skipped items; returns their ids.
    pub fn clear_finished(&self) -> Vec<TransferId> {
        let mut state = self.state.lock().unwrap();
        let (done, keep): (Vec<_>, Vec<_>) = state.items.drain(..).partition(|i| {
            matches!(i.status, Status::Completed | Status::Failed | Status::Skipped)
        });
        state.items = keep;
        done.into_iter().map(|i| i.id).collect()
    }

    pub fn is_running(&self) -> bool {
        self.state.lock().unwrap().running
    }

    async fn run(self: Arc<Self>) {
        loop {
            let next = {
                let mut state = self.state.lock().unwrap();
                match state.items.iter_mut().find(|i| i.status == Status::Queued) {
                    Some(item) => {
                        item.status = Status::Active;
                        Some((item.id, item.request.clone()))
                    }
                    None => {
                        state.running = false;
                        state.policy = None;
                        // Under the lock: a round started by a concurrent
                        // enqueue can only report after this one ended.
                        self.observer.queue_drained(std::mem::take(&mut state.round));
                        let timer = self.rt.spawn(close_when_idle(Arc::downgrade(&self)));
                        if let Some(old) = state.idle_timer.replace(timer.abort_handle()) {
                            old.abort();
                        }
                        None
                    }
                }
            };
            let Some((id, request)) = next else { return };
            self.observer.status_changed(id, Status::Active, None);
            let (status, error) = match self.process(id, &request).await {
                Ok(true) => (Status::Completed, None),
                Ok(false) => (Status::Skipped, None),
                Err(e) => (Status::Failed, Some(e.to_string())),
            };
            {
                let mut state = self.state.lock().unwrap();
                if let Some(item) = state.items.iter_mut().find(|i| i.id == id) {
                    item.status = status;
                }
                match (status, request.direction) {
                    (Status::Completed, Direction::Upload) => state.round.uploads_completed += 1,
                    (Status::Completed, Direction::Download) => state.round.downloads_completed += 1,
                    (Status::Failed, _) => state.round.failed += 1,
                    _ => {}
                }
                if status == Status::Completed {
                    state.round.last_completed = Some((request.filename.clone(), request.direction));
                }
            }
            self.observer.status_changed(id, status, error);
        }
    }

    /// The queue's own connection: opened on first use and replaced when
    /// it is lost (see `note_failure`). There is no fallback to the browse
    /// connection: an error here fails the transfer.
    async fn transfer_connection(&self) -> Result<Arc<ConnectionHandle>, ProtocolError> {
        let mut slot = self.transfer_conn.lock().await;
        if let Some(conn) = slot.as_ref() {
            let suspect = self.transfer_suspect.swap(false, Ordering::SeqCst);
            if conn.is_connected() && (!suspect || conn.check_alive().await.is_ok()) {
                return Ok(conn.clone());
            }
        }
        // A lost connection is dropped, not disconnected: it has nothing
        // left to close cleanly.
        *slot = None;
        let conn = Arc::new(self.conn.open_sibling().await?);
        self.transfer_suspect.store(false, Ordering::SeqCst);
        *slot = Some(conn.clone());
        Ok(conn)
    }

    /// React to an operation on the transfer connection `conn` that failed.
    ///
    /// The protocols notice a connection the server or the network dropped
    /// only when they use it, and `is_connected` does not show it. So:
    /// - errors that always mean the connection is gone (`ConnectionFailed`,
    ///   `NotConnected`, `Timeout`, `Io`) discard it at once. `Io` may also
    ///   be a local file error; then a working connection is reopened,
    ///   which costs a login but never a stuck queue.
    /// - an interruption (pause, cancel) leaves it alone; a failed cleanup
    ///   already shows in `is_connected`.
    /// - anything else (e.g. `TransferFailed`, which FTP and SFTP also use
    ///   for a broken connection) marks it suspect: the next transfer checks
    ///   it with one round trip before using it again.
    async fn note_failure(&self, conn: &Arc<ConnectionHandle>, error: &ProtocolError) {
        match error {
            ProtocolError::Interrupted(_) => {}
            e if is_connection_error(e) => {
                let mut slot = self.transfer_conn.lock().await;
                if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, conn)) {
                    *slot = None;
                }
            }
            _ => self.transfer_suspect.store(true, Ordering::SeqCst),
        }
    }

    /// Close the transfer connection unless a new round has started.
    async fn close_idle_connection(&self) {
        // Holding the slot keeps a new round from picking up the
        // connection while it is closed; that round opens a new one.
        let mut slot = self.transfer_conn.lock().await;
        if self.is_running() {
            return;
        }
        if let Some(conn) = slot.take() {
            if let Err(e) = conn.disconnect().await {
                log::debug!("Closing the idle transfer connection failed: {e}");
            }
        }
    }

    /// Conflict check and transfer. `Ok(false)` = skipped.
    async fn process(&self, id: TransferId, request: &TransferRequest) -> Result<bool, ProtocolError> {
        let mut local_path = request.local_path.clone();
        let mut remote_path = request.remote_path.clone();
        let conn = self.transfer_connection().await?;

        let existing = match self.existing_destination(&conn, request).await {
            Ok(existing) => existing,
            Err(e) => {
                self.note_failure(&conn, &e).await;
                return Err(e);
            }
        };
        if let Some((dest_size, dest_modified)) = existing {
            let remembered = self.state.lock().unwrap().policy;
            let action = match remembered {
                Some(action) => action,
                None => match self.resolver.resolve(&request.filename).await {
                    Some(resolution) => {
                        if resolution.apply_to_queue {
                            self.state.lock().unwrap().policy = Some(resolution.action);
                        }
                        resolution.action
                    }
                    None => ConflictAction::Skip,
                },
            };
            let (source_size, source_modified) = self.source_info(&conn, request).await;
            let dest = match request.direction {
                Direction::Upload => remote_path.clone(),
                Direction::Download => local_path.display().to_string(),
            };
            let (proceed, new_dest) =
                should_transfer(action, source_size, source_modified, dest_size, dest_modified, &dest);
            if !proceed {
                return Ok(false);
            }
            match request.direction {
                Direction::Upload => remote_path = new_dest,
                Direction::Download => local_path = PathBuf::from(new_dest),
            }
        }

        let (tx, rx) = async_channel::unbounded::<TransferProgress>();
        let observer = self.observer.clone();
        let forward = runtime().spawn(async move {
            while let Ok(p) = rx.recv().await {
                observer.progress(id, p.bytes_transferred, p.total_bytes);
            }
        });
        let result = match request.direction {
            Direction::Upload => conn.upload(&local_path, &remote_path, 0, Some(tx), TransferControl::new()).await,
            Direction::Download => conn.download(&remote_path, &local_path, 0, Some(tx), TransferControl::new()).await,
        };
        // All progress events arrive before the final status.
        let _ = forward.await;
        if let Err(e) = &result {
            self.note_failure(&conn, e).await;
        }
        result.map(|()| true)
    }

    /// Size and modification time of the destination if it exists. A
    /// destination whose folder cannot be listed counts as existing with
    /// unknown metadata, so the conflict question protects it instead of an
    /// upload overwriting it unasked. If the listing failed because the
    /// connection is gone (also checked with one round trip), the transfer
    /// fails with that error instead: there is nothing to ask about.
    async fn existing_destination(
        &self,
        conn: &ConnectionHandle,
        request: &TransferRequest,
    ) -> Result<Option<(Option<u64>, Option<i64>)>, ProtocolError> {
        match request.direction {
            Direction::Upload => match conn.list_dir(remote_parent(&request.remote_path)).await {
                Ok(entries) => Ok(remote_file_exists(&entries, &request.filename)
                    .map(|e| (Some(e.size), e.modified))),
                Err(e) if is_connection_error(&e) => Err(e),
                Err(e) => match conn.check_alive().await {
                    Ok(()) => Ok(Some((None, None))),
                    Err(dead) if is_connection_error(&dead) => Err(dead),
                    // The listing's own message says more than the check's.
                    Err(_) => Err(ProtocolError::ConnectionFailed(e.to_string())),
                },
            },
            Direction::Download => Ok(if request.local_path.is_file() {
                local_file_info(&request.local_path).map(|(size, modified)| (Some(size), modified))
            } else {
                None
            }),
        }
    }

    async fn source_info(&self, conn: &ConnectionHandle, request: &TransferRequest) -> (u64, Option<i64>) {
        match request.direction {
            Direction::Upload => local_file_info(&request.local_path).unwrap_or((0, None)),
            Direction::Download => match conn.list_dir(remote_parent(&request.remote_path)).await {
                Ok(entries) => remote_file_exists(&entries, &request.filename)
                    .map(|e| (e.size, e.modified))
                    .unwrap_or((0, None)),
                Err(_) => (0, None),
            },
        }
    }
}

/// Errors after which a connection is certainly unusable.
fn is_connection_error(error: &ProtocolError) -> bool {
    matches!(
        error,
        ProtocolError::ConnectionFailed(_)
            | ProtocolError::NotConnected
            | ProtocolError::Timeout(_)
            | ProtocolError::Io(_)
    )
}

/// The idle timer started at the end of a round. Holds the queue weakly: a
/// dropped queue takes its connection with it.
async fn close_when_idle(queue: Weak<TransferQueue>) {
    tokio::time::sleep(IDLE_DISCONNECT).await;
    if let Some(queue) = queue.upgrade() {
        queue.close_idle_connection().await;
    }
}

fn remote_parent(path: &str) -> &str {
    path.rsplit_once('/')
        .map(|(dir, _)| if dir.is_empty() { "/" } else { dir })
        .unwrap_or("/")
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::connection::{ConnectionHandle, ProtocolFactory};
    use crate::testing::MemoryProtocol;
    use crate::transfer::{ConflictAction, ConflictResolution, Direction, Status, TransferId, TransferRequest};

    const FUTURE: i64 = 4_102_444_800; // 2100-01-01

    #[derive(Debug, Clone, PartialEq)]
    enum Event {
        Added(TransferId, String),
        Status(TransferId, Status, Option<String>),
        Progress(TransferId, u64),
    }

    struct RecordingObserver {
        events: Mutex<Vec<Event>>,
        drained: Mutex<mpsc::Sender<QueueSummary>>,
    }

    impl TransferObserver for RecordingObserver {
        fn item_added(&self, info: TransferInfo) {
            self.events.lock().unwrap().push(Event::Added(info.id, info.request.filename));
        }
        fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
            self.events.lock().unwrap().push(Event::Status(id, status, error));
        }
        fn progress(&self, id: TransferId, bytes_transferred: u64, _total: Option<u64>) {
            self.events.lock().unwrap().push(Event::Progress(id, bytes_transferred));
        }
        fn queue_drained(&self, summary: QueueSummary) {
            let _ = self.drained.lock().unwrap().send(summary);
        }
    }

    impl RecordingObserver {
        fn final_status(&self, id: TransferId) -> Option<(Status, Option<String>)> {
            self.events.lock().unwrap().iter().rev().find_map(|e| match e {
                Event::Status(i, s, err) if *i == id && *s != Status::Active => Some((*s, err.clone())),
                _ => None,
            })
        }
        fn active_order(&self) -> Vec<TransferId> {
            self.events.lock().unwrap().iter().filter_map(|e| match e {
                Event::Status(i, Status::Active, _) => Some(*i),
                _ => None,
            }).collect()
        }
    }

    struct ScriptedResolver {
        answers: Mutex<VecDeque<Option<ConflictResolution>>>,
        calls: AtomicUsize,
        gate: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait::async_trait]
    impl ConflictResolver for ScriptedResolver {
        async fn resolve(&self, _filename: &str) -> Option<ConflictResolution> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            self.answers.lock().unwrap().pop_front().flatten()
        }
    }

    struct Fixture {
        queue: Arc<TransferQueue>,
        server: MemoryProtocol,
        observer: Arc<RecordingObserver>,
        resolver: Arc<ScriptedResolver>,
        drained: mpsc::Receiver<QueueSummary>,
        local: PathBuf,
    }

    fn fixture(server: MemoryProtocol, answers: Vec<Option<ConflictResolution>>, gate: Option<Arc<tokio::sync::Notify>>) -> Fixture {
        let sibling = server.clone();
        let factory: ProtocolFactory = Arc::new(move || Box::new(sibling.handle()));
        fixture_with(server, answers, gate, factory)
    }

    /// Like `fixture`; `factory` builds the queue's transfer connection.
    /// The browse connection has gone through `connect`, like a real one.
    fn fixture_with(server: MemoryProtocol, answers: Vec<Option<ConflictResolution>>, gate: Option<Arc<tokio::sync::Notify>>, factory: ProtocolFactory) -> Fixture {
        let local = std::env::temp_dir().join(format!("cargo-queue-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let (tx, drained) = mpsc::channel();
        let observer = Arc::new(RecordingObserver { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let resolver = Arc::new(ScriptedResolver { answers: Mutex::new(answers.into()), calls: AtomicUsize::new(0), gate });
        let browse = server.connected_handle().expect("browse connection");
        let conn = Arc::new(ConnectionHandle::from_protocol_with_factory(Box::new(browse), "t".into(), "/".into(), factory));
        let queue = TransferQueue::new(conn, observer.clone(), resolver.clone());
        Fixture { queue, server, observer, resolver, drained, local }
    }

    impl Fixture {
        fn local_file(&self, name: &str, data: &[u8]) -> PathBuf {
            let path = self.local.join(name);
            std::fs::write(&path, data).unwrap();
            path
        }
        fn upload(&self, name: &str, data: &[u8]) -> TransferRequest {
            TransferRequest { filename: name.into(), local_path: self.local_file(name, data), remote_path: format!("/srv/{name}"), direction: Direction::Upload }
        }
        fn wait_drained(&self) -> QueueSummary {
            self.drained.recv_timeout(Duration::from_secs(10)).expect("queue drained")
        }
        /// `wait_drained` for tests on a (paused) tokio runtime: polls in
        /// small sleeps, so paused time never jumps to a far-away timer.
        async fn wait_drained_async(&self) -> QueueSummary {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok(summary) = self.drained.try_recv() {
                    return summary;
                }
                assert!(std::time::Instant::now() < deadline, "queue did not drain");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        fn transfer_conn(&self) -> Option<Arc<ConnectionHandle>> {
            runtime().block_on(self.queue.transfer_conn.lock()).clone()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.local);
        }
    }

    fn answer(action: ConflictAction, apply_to_queue: bool) -> Option<ConflictResolution> {
        Some(ConflictResolution { action, apply_to_queue })
    }

    #[test]
    fn processes_in_order_and_reports_summary() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/d.txt", b"dl", 1), vec![], None);
        let download = TransferRequest { filename: "d.txt".into(), local_path: f.local.join("d.txt"), remote_path: "/srv/d.txt".into(), direction: Direction::Download };
        let ids = f.queue.enqueue(vec![f.upload("u1.txt", b"1"), f.upload("u2.txt", b"2"), download]);
        let summary = f.wait_drained();

        assert_eq!(f.observer.active_order(), ids);
        assert_eq!(summary, QueueSummary { uploads_completed: 2, downloads_completed: 1, failed: 0, last_completed: Some(("d.txt".into(), Direction::Download)) });
        assert_eq!(f.server.file("/srv/u2.txt").as_deref(), Some(&b"2"[..]));
        assert_eq!(std::fs::read(f.local.join("d.txt")).unwrap(), b"dl");
        let added = f.observer.events.lock().unwrap().iter().filter(|e| matches!(e, Event::Added(..))).count();
        assert_eq!(added, 3);
    }

    #[test]
    fn conflict_actions_follow_should_transfer() {
        let cases = [
            (ConflictAction::Overwrite, 1, Status::Completed, "new"),
            (ConflictAction::Skip, 1, Status::Skipped, "old"),
            (ConflictAction::Rename, 1, Status::Completed, "old"),
            (ConflictAction::OverwriteIfSizeDiffers, 1, Status::Skipped, "old"),
            (ConflictAction::OverwriteIfNewer, FUTURE, Status::Skipped, "old"),
        ];
        for (action, server_mtime, expected, content) in cases {
            let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", server_mtime);
            let f = fixture(server, vec![answer(action, false)], None);
            let ids = f.queue.enqueue(vec![f.upload("a.txt", b"new")]);
            f.wait_drained();
            assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(expected), "{action:?}");
            assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(content.as_bytes()), "{action:?}");
            if action == ConflictAction::Rename {
                assert_eq!(f.server.file("/srv/a (1).txt").as_deref(), Some(&b"new"[..]));
            }
        }
    }

    #[test]
    fn failed_destination_listing_asks_instead_of_overwriting() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 1);
        server.set_listing_fails(true);
        let f = fixture(server, vec![answer(ConflictAction::Skip, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"new")]);
        f.wait_drained();
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Skipped));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"old"[..]));
    }

    #[test]
    fn apply_to_queue_asks_once() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"o", 1).with_file("/srv/b.txt", b"o", 1).with_file("/srv/c.txt", b"o", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, true)], None);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"n"), f.upload("b.txt", b"n"), f.upload("c.txt", b"n")]);
        f.wait_drained();
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
        for id in ids {
            assert_eq!(f.observer.final_status(id).map(|s| s.0), Some(Status::Completed));
        }
    }

    #[test]
    fn dismissed_conflict_skips() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"o", 1);
        let f = fixture(server, vec![None], None);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"n"), f.upload("b.txt", b"n")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Skipped));
        assert_eq!(f.observer.final_status(ids[1]).map(|s| s.0), Some(Status::Completed));
    }

    #[test]
    fn policy_resets_after_drain() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"o", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, true), answer(ConflictAction::Overwrite, false)], None);
        f.queue.enqueue(vec![f.upload("a.txt", b"n1")]);
        f.wait_drained();
        f.queue.enqueue(vec![f.upload("a.txt", b"n2")]);
        f.wait_drained();
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn failures_do_not_stop_the_queue() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        f.server.set_offline(true);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"1"), f.upload("b.txt", b"2"), f.upload("c.txt", b"3")]);
        let summary = f.wait_drained();
        for id in ids {
            let (status, error) = f.observer.final_status(id).unwrap();
            assert_eq!(status, Status::Failed);
            assert!(!error.unwrap_or_default().is_empty());
        }
        assert_eq!(summary.failed, 3);
        assert!(!f.queue.is_running());
    }

    #[test]
    fn enqueue_while_running_appends() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"o", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], Some(gate.clone()));
        let mut ids = f.queue.enqueue(vec![f.upload("a.txt", b"n")]);
        for _ in 0..200 {
            if f.resolver.calls.load(Ordering::SeqCst) == 1 { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.queue.is_running());
        ids.extend(f.queue.enqueue(vec![f.upload("b.txt", b"n"), f.upload("c.txt", b"n")]));
        gate.notify_one();
        let summary = f.wait_drained();
        assert_eq!(summary.uploads_completed, 3);
        assert_eq!(f.observer.active_order(), ids);
        assert!(f.drained.recv_timeout(Duration::from_millis(300)).is_err(), "drained twice");
    }

    #[test]
    fn enqueue_front_runs_before_waiting_items() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"o", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], Some(gate.clone()));
        let first = f.queue.enqueue(vec![f.upload("a.txt", b"n")]);
        for _ in 0..200 {
            if f.resolver.calls.load(Ordering::SeqCst) == 1 { break; }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.queue.is_running());
        let waiting = f.queue.enqueue(vec![f.upload("b.txt", b"n"), f.upload("c.txt", b"n")]);
        let front = f.queue.enqueue_front(vec![f.upload("f.txt", b"n")]);
        gate.notify_one();
        let summary = f.wait_drained();
        assert_eq!(summary.uploads_completed, 4);
        let expected: Vec<_> = first.into_iter().chain(front).chain(waiting).collect();
        assert_eq!(f.observer.active_order(), expected);
    }

    #[test]
    fn download_into_missing_dir_fails() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/d.txt", b"d", 1), vec![], None);
        let request = TransferRequest { filename: "d.txt".into(), local_path: f.local.join("missing/d.txt"), remote_path: "/srv/d.txt".into(), direction: Direction::Download };
        let ids = f.queue.enqueue(vec![request]);
        let summary = f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        assert_eq!(summary.failed, 1);
    }

    #[test]
    fn ids_are_unique_across_queues() {
        let a = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        let b = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        let ids_a = a.queue.enqueue(vec![a.upload("x.txt", b"1")]);
        let ids_b = b.queue.enqueue(vec![b.upload("x.txt", b"1")]);
        a.wait_drained();
        b.wait_drained();
        assert_ne!(ids_a[0], ids_b[0]);
    }

    #[test]
    fn summary_counts_only_this_round() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        f.queue.enqueue(vec![f.upload("a.txt", b"1"), f.upload("b.txt", b"2")]);
        f.wait_drained();
        // No clear_finished in between: round 2 must still report only itself.
        f.queue.enqueue(vec![f.upload("c.txt", b"3")]);
        let summary = f.wait_drained();
        assert_eq!(summary.uploads_completed, 1);
        assert_eq!(summary.last_completed, Some(("c.txt".into(), Direction::Upload)));
    }

    #[test]
    fn clear_finished_removes_done_items() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        let mut ids = f.queue.enqueue(vec![f.upload("a.txt", b"1"), f.upload("b.txt", b"2"), f.upload("c.txt", b"3")]);
        f.wait_drained();
        let mut cleared = f.queue.clear_finished();
        cleared.sort_by_key(|i| i.0);
        ids.sort_by_key(|i| i.0);
        assert_eq!(cleared, ids);
        assert!(f.queue.clear_finished().is_empty());
    }

    #[test]
    fn transfer_connection_opens_lazily() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        assert_eq!(f.server.connect_count(), 1, "no second login before the first transfer");
        assert!(f.transfer_conn().is_none());
        f.queue.enqueue(vec![f.upload("a.txt", b"1"), f.upload("b.txt", b"2")]);
        assert_eq!(f.wait_drained().uploads_completed, 2);
        assert_eq!(f.server.connect_count(), 2, "both transfers of the round share one connection");
        // The next round within the idle time reuses it as well.
        f.queue.enqueue(vec![f.upload("c.txt", b"3")]);
        f.wait_drained();
        assert_eq!(f.server.connect_count(), 2);
        assert!(f.queue.connection().is_connected(), "connection() stays the browse handle");
    }

    #[test]
    fn browsing_is_not_blocked_by_transfer() {
        // 64 steps of 4 KB at 30 ms: about 2 s.
        let server = MemoryProtocol::new().with_dir("/srv");
        server.set_chunk_delay(Duration::from_millis(30));
        let f = fixture(server, vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &vec![1u8; 256 * 1024])]);
        let started = std::time::Instant::now();
        while !f.observer.events.lock().unwrap().iter().any(|e| matches!(e, Event::Progress(..))) {
            assert!(started.elapsed() < Duration::from_secs(5), "transfer did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        let listed = std::time::Instant::now();
        let entries = runtime().block_on(f.queue.connection().list_dir("/")).unwrap();
        assert!(listed.elapsed() < Duration::from_millis(200), "listing took {:?}", listed.elapsed());
        assert!(entries.iter().any(|e| e.name == "srv"));
        assert!(f.observer.final_status(ids[0]).is_none(), "transfer still running while listing");
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Completed));
    }

    #[tokio::test(start_paused = true)]
    async fn idle_transfer_connection_is_closed() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        f.queue.enqueue(vec![f.upload("a.txt", b"1")]);
        f.wait_drained_async().await;
        let transfer = f.queue.transfer_conn.lock().await.clone().expect("transfer connection open");
        assert!(transfer.is_connected());
        assert_eq!(f.server.connect_count(), 2);

        tokio::time::advance(IDLE_DISCONNECT - Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert!(f.queue.transfer_conn.lock().await.is_some(), "closed before the idle time ran out");
        assert!(transfer.is_connected());

        tokio::time::advance(Duration::from_secs(2)).await;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while transfer.is_connected() {
            assert!(std::time::Instant::now() < deadline, "idle transfer connection stays open");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(f.queue.transfer_conn.lock().await.is_none());
        assert!(f.queue.connection().is_connected(), "the browse handle stays connected");

        let ids = f.queue.enqueue(vec![f.upload("b.txt", b"2")]);
        f.wait_drained_async().await;
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Completed));
        assert_eq!(f.server.connect_count(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn new_round_cancels_idle_timer() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        f.queue.enqueue(vec![f.upload("a.txt", b"1")]);
        f.wait_drained_async().await;
        tokio::time::advance(Duration::from_secs(40)).await;
        f.queue.enqueue(vec![f.upload("b.txt", b"2")]);
        f.wait_drained_async().await;
        let transfer = f.queue.transfer_conn.lock().await.clone().expect("transfer connection open");
        // 70 s after the first round, but only 30 s after the second.
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
        assert!(f.queue.transfer_conn.lock().await.is_some(), "the first round's timer closed it");
        assert!(transfer.is_connected());
        assert_eq!(f.server.connect_count(), 2);
    }

    #[test]
    fn stale_transfer_connection_is_replaced() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        f.queue.enqueue(vec![f.upload("a.txt", b"1")]);
        f.wait_drained();
        let transfer = f.transfer_conn().expect("transfer connection open");
        runtime().block_on(transfer.disconnect()).unwrap();
        assert!(!transfer.is_connected());

        let ids = f.queue.enqueue(vec![f.upload("b.txt", b"2")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.connect_count(), 3);
        assert!(f.transfer_conn().unwrap().is_connected());
    }

    #[test]
    fn sibling_open_failure_fails_item() {
        let refusing = MemoryProtocol::new();
        refusing.set_offline(true);
        let factory: ProtocolFactory = Arc::new(move || Box::new(refusing.handle()));
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 1);
        let f = fixture_with(server, vec![answer(ConflictAction::Overwrite, false)], None, factory);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"new")]);
        let summary = f.wait_drained();
        let (status, error) = f.observer.final_status(ids[0]).unwrap();
        assert_eq!(status, Status::Failed);
        assert!(error.unwrap_or_default().contains("server offline"));
        assert_eq!(summary.failed, 1);
        // No fallback to the browse connection: nothing was asked or written.
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0);
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"old"[..]));
        assert!(f.transfer_conn().is_none());
    }

    #[test]
    fn browse_disconnect_keeps_transfers_running() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], None);
        runtime().block_on(f.queue.connection().disconnect()).unwrap();
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"new")]);
        f.wait_drained();
        // The conflict check listed /srv over the transfer connection.
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Completed));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"new"[..]));
    }
    /// A transfer fails because the server dropped the transfer connection
    /// (reported as `error`); the retry must open a new one and complete.
    /// An upload hits the drop in the conflict check's listing, a download
    /// (no remote listing without a conflict) in the transfer itself.
    fn retry_after_dropped_connection(error: fn(String) -> ProtocolError, direction: Direction) {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/d.txt", b"d", 1), vec![], None);
        let request = |f: &Fixture| match direction {
            Direction::Upload => f.upload("b.txt", b"2"),
            Direction::Download => TransferRequest { filename: "d.txt".into(), local_path: f.local.join("d.txt"), remote_path: "/srv/d.txt".into(), direction },
        };
        f.queue.enqueue(vec![f.upload("a.txt", b"1")]);
        f.wait_drained();
        assert_eq!(f.server.connect_count(), 2);
        f.server.drop_connections(error);
        assert!(f.transfer_conn().unwrap().is_connected(), "the drop goes unnoticed");

        let failed = f.queue.enqueue(vec![request(&f)]);
        f.wait_drained();
        let (status, message) = f.observer.final_status(failed[0]).unwrap();
        assert_eq!(status, Status::Failed);
        assert!(message.unwrap_or_default().contains("connection reset"));

        // A failed download may leave a partial file: overwrite it.
        let _ = std::fs::remove_file(f.local.join("d.txt"));
        let retried = f.queue.enqueue(vec![request(&f)]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(retried[0]), Some((Status::Completed, None)));
        match direction {
            Direction::Upload => assert_eq!(f.server.file("/srv/b.txt").as_deref(), Some(&b"2"[..])),
            Direction::Download => assert_eq!(std::fs::read(f.local.join("d.txt")).unwrap(), b"d"),
        }
        assert_eq!(f.server.connect_count(), 3);
    }

    #[test]
    fn dropped_transfer_connection_is_reopened() {
        retry_after_dropped_connection(ProtocolError::ConnectionFailed, Direction::Upload);
        retry_after_dropped_connection(ProtocolError::ConnectionFailed, Direction::Download);
    }

    #[test]
    fn transfer_failure_checks_the_connection_before_reuse() {
        // FTP and SFTP report most broken connections as TransferFailed.
        retry_after_dropped_connection(ProtocolError::TransferFailed, Direction::Upload);
        retry_after_dropped_connection(ProtocolError::TransferFailed, Direction::Download);
    }

    #[test]
    fn failed_transfer_keeps_a_live_connection() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        let missing = TransferRequest { filename: "x.txt".into(), local_path: f.local.join("x.txt"), remote_path: "/srv/x.txt".into(), direction: Direction::Download };
        let ids = f.queue.enqueue(vec![missing, f.upload("a.txt", b"1")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        assert_eq!(f.observer.final_status(ids[1]).map(|s| s.0), Some(Status::Completed));
        assert_eq!(f.server.connect_count(), 2, "the check found the connection alive");
    }
}
