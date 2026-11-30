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

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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
}

/// Process-wide, so ids stay unique when a frontend mirrors several queues
/// (e.g. a finishing queue of a closed connection next to a new one).
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct TransferQueue {
    conn: Arc<ConnectionHandle>,
    observer: Arc<dyn TransferObserver>,
    resolver: Arc<dyn ConflictResolver>,
    state: Mutex<State>,
}

impl TransferQueue {
    pub fn new(
        conn: Arc<ConnectionHandle>,
        observer: Arc<dyn TransferObserver>,
        resolver: Arc<dyn ConflictResolver>,
    ) -> Arc<Self> {
        Arc::new(Self {
            conn,
            observer,
            resolver,
            state: Mutex::new(State::default()),
        })
    }

    /// The connection this queue transfers over.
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
            }
            start
        };
        if start {
            let queue = self.clone();
            runtime().spawn(async move { queue.run().await });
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

    /// Conflict check and transfer. `Ok(false)` = skipped.
    async fn process(&self, id: TransferId, request: &TransferRequest) -> Result<bool, ProtocolError> {
        let mut local_path = request.local_path.clone();
        let mut remote_path = request.remote_path.clone();

        if let Some((dest_size, dest_modified)) = self.existing_destination(request).await {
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
            let (source_size, source_modified) = self.source_info(request).await;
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
            Direction::Upload => self.conn.upload(&local_path, &remote_path, 0, Some(tx), TransferControl::new()).await,
            Direction::Download => self.conn.download(&remote_path, &local_path, 0, Some(tx), TransferControl::new()).await,
        };
        // All progress events arrive before the final status.
        let _ = forward.await;
        result.map(|()| true)
    }

    /// Size and date of the destination if it already exists.
    /// Size and modification time of the destination if it exists. A
    /// destination whose folder cannot be listed counts as existing with
    /// unknown metadata, so the conflict question protects it instead of an
    /// upload overwriting it unasked. Without a connection the upload fails
    /// on its own, so there is nothing to ask about.
    async fn existing_destination(&self, request: &TransferRequest) -> Option<(Option<u64>, Option<i64>)> {
        match request.direction {
            Direction::Upload => match self.conn.list_dir(remote_parent(&request.remote_path)).await {
                Ok(entries) => {
                    remote_file_exists(&entries, &request.filename).map(|e| (Some(e.size), e.modified))
                }
                Err(ProtocolError::ConnectionFailed(_) | ProtocolError::NotConnected) => None,
                Err(_) => Some((None, None)),
            },
            Direction::Download => {
                if request.local_path.is_file() {
                    local_file_info(&request.local_path).map(|(size, modified)| (Some(size), modified))
                } else {
                    None
                }
            }
        }
    }

    async fn source_info(&self, request: &TransferRequest) -> (u64, Option<i64>) {
        match request.direction {
            Direction::Upload => local_file_info(&request.local_path).unwrap_or((0, None)),
            Direction::Download => match self.conn.list_dir(remote_parent(&request.remote_path)).await {
                Ok(entries) => remote_file_exists(&entries, &request.filename)
                    .map(|e| (e.size, e.modified))
                    .unwrap_or((0, None)),
                Err(_) => (0, None),
            },
        }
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
    use crate::connection::ConnectionHandle;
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
        let local = std::env::temp_dir().join(format!("cargo-queue-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let (tx, drained) = mpsc::channel();
        let observer = Arc::new(RecordingObserver { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let resolver = Arc::new(ScriptedResolver { answers: Mutex::new(answers.into()), calls: AtomicUsize::new(0), gate });
        let conn = Arc::new(ConnectionHandle::from_protocol(Box::new(server.handle()), "t".into(), "/".into()));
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
}
