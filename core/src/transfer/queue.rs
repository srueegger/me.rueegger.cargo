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
//! round. A round ends when no item is `Queued`, `Active` or `Paused` any
//! more: then [`TransferObserver::queue_drained`] fires and the remembered
//! answer is forgotten. A round whose remaining items are all paused rests
//! without draining; resuming them continues the same round.
//!
//! Items can be paused, resumed, cancelled and retried. A running transfer
//! is stopped through its [`TransferControl`]; the worker then sets the new
//! status. A paused or failed item keeps the partial file it wrote and
//! continues it on resume, unless the source changed since. A cancelled item
//! deletes the partial file it created, never a destination it did not write
//! to or one it continued at the user's request.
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
use crate::protocol::{Interruption, ProtocolError, TransferControl, TransferProgress};
use crate::transfer::{
    local_file_info, remote_file_exists, resume_offset, should_transfer, ConflictAction,
    ConflictResolution, Direction, Overwrite, RateMeter, Status, TransferId, TransferRequest,
};

#[derive(Debug, Clone)]
pub struct TransferInfo {
    pub id: TransferId,
    pub request: TransferRequest,
    pub status: Status,
    /// The item left a partial destination file of its own (paused, failed,
    /// or cancelled with a failed delete). For display only.
    pub partial: bool,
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

/// The `error` of a `Cancelled` status when cancelling deleted a file that
/// existed before the transfer and was being overwritten (already damaged).
/// A fixed token, not a text: the frontends show their own message for it.
pub const OVERWRITTEN_FILE_REMOVED: &str = "cargo:overwritten-file-removed";

/// The `error` of a `Skipped` status when an upload with
/// [`Overwrite::IfUnchanged`] found the server file changed or gone.
/// A fixed token, not a text: the frontends show their own message for it.
pub const REMOTE_CHANGED: &str = "cargo:remote-changed";

/// Receives everything the queue does.
///
/// Callbacks run on a tokio thread, some of them while the queue's internal
/// lock is held (that is what keeps the order of events fixed). They must
/// return quickly and must not call back into the queue; forward the event
/// to the frontend's own thread instead.
pub trait TransferObserver: Send + Sync {
    fn item_added(&self, info: TransferInfo);
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>);
    /// `bytes_per_second` is the average over the last 5 seconds, `None`
    /// during the first second of a transfer (or after it started over).
    /// Events come at most every 100 ms, plus one when the transfer stops.
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>, bytes_per_second: Option<u64>);
    /// Nothing is `Queued`, `Active` or `Paused` any more. `summary` covers
    /// only this round.
    fn queue_drained(&self, summary: QueueSummary);
    /// The item left the queue (`remove`, `clear_*`, `discard_inactive`).
    fn item_removed(&self, id: TransferId);
}

#[async_trait::async_trait]
pub trait ConflictResolver: Send + Sync {
    /// Ask what to do with an existing destination. `None` (dialog closed)
    /// skips the file and is not remembered. `source_size` is 0 when the
    /// source could not be inspected, `dest_size` `None` when the
    /// destination could not. Offer [`ConflictAction::Resume`] only when
    /// the destination is smaller than the source; the queue checks again
    /// and overwrites when continuing is not safe.
    async fn resolve(&self, filename: &str, source_size: u64, dest_size: Option<u64>) -> Option<ConflictResolution>;
}

/// Size and modification time of a file.
type Stamp = (u64, Option<i64>);

/// What a destination looked like: `None` means there was no file.
type Fingerprint = Option<Stamp>;

/// A destination an item has written to, and what tells that it is still
/// the item's own: nobody else may have written it since.
#[derive(Debug, Clone)]
struct Written {
    direction: Direction,
    local_path: PathBuf,
    remote_path: String,
    /// The destination before the item's first write; `None` if unknown.
    before: Option<Fingerprint>,
    /// The destination when the item last stopped; `None` while it writes
    /// or when it could not be checked.
    after_stop: Option<Fingerprint>,
    /// Bytes the transfer reported as written completely (its last
    /// progress event; the protocols send one when they stop early).
    confirmed: u64,
    /// The item's first write continued the file it found (conflict answer
    /// `Resume`) instead of replacing it. `before` is then that file, which
    /// is the user's, not the item's: the item only appends to it, and a
    /// cancel leaves it in place.
    continued: bool,
}

/// Whose content a destination holds now.
#[derive(Debug, PartialEq)]
enum Owner {
    /// The item's partial file (or nothing could tell otherwise).
    Item,
    /// Still the file that was there before the item's first write: the
    /// transfer failed before it wrote anything.
    Untouched,
    /// Changed since the item stopped: someone else wrote it.
    Foreign,
}

impl Written {
    /// The path written to, on the side it is written.
    fn path(&self) -> String {
        dest_path(self.direction, &self.local_path, &self.remote_path)
    }

    /// A continued file that did not grow: the item appended nothing, even
    /// if opening it to append changed its time (some servers do).
    fn continued_untouched(&self, current: Fingerprint) -> bool {
        let size = |f: Option<Fingerprint>| f.flatten().map(|(size, _)| size);
        self.continued && current.is_some() && size(Some(current)) == size(self.before)
    }

    /// The item overwrote a file that was there before its first write
    /// (not one it continued): deleting the destination deletes that file.
    fn was_overwritten(&self) -> bool {
        matches!(self.before, Some(Some(_))) && !self.continued
    }

    fn owner(&self, current: Fingerprint) -> Owner {
        if self.after_stop.is_some_and(|stopped| stopped != current) {
            Owner::Foreign
        } else if self.after_stop.is_none()
            && current.is_some_and(|(size, _)| size > self.confirmed)
        {
            // Without a fingerprint from the stop (e.g. an upload whose
            // connection dropped) only the size can tell: the item cannot
            // have written more than it confirmed. A chunk that reached the
            // server in part before the connection failed also counts as
            // foreign; that costs a conflict question, never a file. A
            // foreign file no larger than the confirmed bytes goes
            // unnoticed; the size and source checks of the resume are all
            // that guard it then.
            Owner::Foreign
        } else if self.before == Some(current) || self.continued_untouched(current) {
            Owner::Untouched
        } else {
            Owner::Item
        }
    }
}

fn dest_path(direction: Direction, local_path: &std::path::Path, remote_path: &str) -> String {
    match direction {
        Direction::Upload => remote_path.to_string(),
        Direction::Download => local_path.display().to_string(),
    }
}

/// One item and what the queue keeps about it besides `info`.
struct Entry {
    info: TransferInfo,
    /// Stops the running transfer. Replaced by a fresh one whenever the
    /// item is queued again.
    control: TransferControl,
    /// The destination this item has written to (`wrote_destination`), at
    /// its effective path after the conflict check (a rename changes it).
    /// Cleared when another item writes the same path.
    written: Option<Written>,
    /// Size and modification time of the source when the transfer started
    /// from zero. A resume continues only while the source still matches.
    source_stamp: Option<Stamp>,
    /// `resume` came while a requested pause had not stopped the transfer
    /// yet: queue it again instead of pausing.
    resume_after_stop: bool,
    /// `discard_inactive` ran while the item was stopping: remove it once
    /// it stopped.
    discard_when_stopped: bool,
    /// The partial file of the cancelled item is being deleted.
    cleaning: bool,
}

impl Entry {
    fn new(info: TransferInfo) -> Self {
        Self {
            info,
            control: TransferControl::new(),
            written: None,
            source_stamp: None,
            resume_after_stop: false,
            discard_when_stopped: false,
            cleaning: false,
        }
    }

    fn status(&self) -> Status {
        self.info.status
    }

    fn set_status(&mut self, status: Status) {
        self.info.status = status;
        self.info.partial = self.written.is_some() && status != Status::Completed;
    }

    /// The destination is no longer this item's (deleted, or written by
    /// someone else).
    fn forget_destination(&mut self) {
        self.written = None;
        self.source_stamp = None;
        self.info.partial = false;
    }
}

#[derive(Default)]
struct State {
    items: Vec<Entry>,
    /// A worker (`run`) is alive.
    running: bool,
    /// A round started and has not drained yet.
    round_open: bool,
    policy: Option<ConflictAction>,
    /// Results of the current round.
    round: QueueSummary,
    /// Closes the transfer connection after a round; a new round aborts it.
    idle_timer: Option<tokio::task::AbortHandle>,
    /// Partial files of cancelled items, deleted by the worker before it
    /// takes the next item. Running them there orders them against every
    /// transfer: none can write a path while its old partial file is
    /// deleted, and no delete runs late.
    cleaning: Vec<(TransferId, Written)>,
}

impl State {
    fn position(&self, id: TransferId) -> Option<usize> {
        self.items.iter().position(|e| e.info.id == id)
    }

    fn entry(&mut self, id: TransferId) -> Option<&mut Entry> {
        self.items.iter_mut().find(|e| e.info.id == id)
    }
}

/// What the worker found when a transfer ended.
enum Outcome {
    Done(Status, Option<String>),
    Paused,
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
        let mut state = self.state.lock().unwrap();
        let mut at = if front {
            state.items.iter().position(|e| e.status() == Status::Queued)
        } else {
            None
        }
        .unwrap_or(state.items.len());
        for request in requests {
            let info = TransferInfo {
                id: TransferId(NEXT_ID.fetch_add(1, Ordering::SeqCst)),
                request,
                status: Status::Queued,
                partial: false,
            };
            ids.push(info.id);
            state.items.insert(at, Entry::new(info.clone()));
            at += 1;
            self.observer.item_added(info);
        }
        if !ids.is_empty() {
            self.start_worker(&mut state);
        }
        ids
    }

    /// Start the worker unless it runs, for a round of transfers. Called
    /// with the state locked, so a worker that is about to end sees the new
    /// item or has already ended.
    fn start_worker(self: &Arc<Self>, state: &mut State) {
        state.round_open = true;
        self.start_cleanup_worker(state);
    }

    /// Start the worker unless it runs, without opening a round: for
    /// deleting partial files only.
    fn start_cleanup_worker(self: &Arc<Self>, state: &mut State) {
        if state.running {
            return;
        }
        state.running = true;
        if let Some(timer) = state.idle_timer.take() {
            timer.abort();
        }
        let queue = self.clone();
        self.rt.spawn(async move { queue.run().await });
    }

    /// Put the item at `index` behind the waiting items, with a fresh
    /// control, and report it as `Queued`.
    fn requeue(&self, state: &mut State, index: usize) {
        let mut entry = state.items.remove(index);
        entry.control = TransferControl::new();
        entry.resume_after_stop = false;
        entry.discard_when_stopped = false;
        entry.set_status(Status::Queued);
        let at = state
            .items
            .iter()
            .rposition(|e| e.status() == Status::Queued)
            .map(|i| i + 1)
            .unwrap_or(index);
        self.observer.status_changed(entry.info.id, Status::Queued, None);
        state.items.insert(at, entry);
    }

    /// `Queued` → `Paused`. An `Active` transfer is asked to stop; the
    /// worker reports `Paused` once it did (within about a second).
    pub fn pause(self: &Arc<Self>, id: TransferId) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(entry) = state.entry(id) else { return false };
        match entry.status() {
            Status::Queued => {
                entry.set_status(Status::Paused);
                self.observer.status_changed(id, Status::Paused, None);
                true
            }
            Status::Active => match entry.control.requested() {
                None => {
                    entry.control.pause();
                    true
                }
                // Paused and resumed while still stopping: stay paused.
                Some(Interruption::Pause) if entry.resume_after_stop => {
                    entry.resume_after_stop = false;
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// `Paused` → `Queued`, behind the waiting items. A transfer that was
    /// asked to pause but has not stopped yet is queued again once it did.
    pub fn resume(self: &Arc<Self>, id: TransferId) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.position(id) else { return false };
        let entry = &mut state.items[index];
        match entry.status() {
            Status::Paused => {
                self.requeue(&mut state, index);
                self.start_worker(&mut state);
                true
            }
            Status::Active if entry.control.requested() == Some(Interruption::Pause) && !entry.resume_after_stop => {
                entry.resume_after_stop = true;
                true
            }
            _ => false,
        }
    }

    /// `Queued`/`Paused` → `Cancelled`. An `Active` transfer is asked to
    /// stop; the worker deletes its partial file and reports `Cancelled`.
    /// A partial file a paused or requeued item wrote earlier is deleted by
    /// the worker before its next item (after a running transfer); a
    /// failure arrives as a second `Cancelled` with the error. A
    /// destination the item never wrote to, or one it continued (conflict
    /// answer `Resume`), is left alone. Deleting a file that existed before
    /// and was being overwritten reports `Cancelled` with
    /// [`OVERWRITTEN_FILE_REMOVED`] (for a paused item as a second event).
    pub fn cancel(self: &Arc<Self>, id: TransferId) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(entry) = state.entry(id) else { return false };
        match entry.status() {
            Status::Queued | Status::Paused => {
                entry.set_status(Status::Cancelled);
                // A snapshot: the delete goes on if the item is removed.
                let written = entry.written.clone();
                entry.cleaning = written.is_some();
                self.observer.status_changed(id, Status::Cancelled, None);
                if let Some(written) = written {
                    state.cleaning.push((id, written));
                    self.start_cleanup_worker(&mut state);
                }
                // With a cleanup the worker drains when it is done.
                self.drain_if_done(&mut state);
                true
            }
            Status::Active if entry.control.requested() != Some(Interruption::Cancel) => {
                entry.control.cancel();
                entry.resume_after_stop = false;
                true
            }
            _ => false,
        }
    }

    /// Cancel every `Queued` item and every `Active` one that is not
    /// stopping for a pause (quitting); returns those it cancelled. Call
    /// `discard_inactive` first: paused items keep their partial files.
    pub fn cancel_running(self: &Arc<Self>) -> Vec<TransferId> {
        let ids: Vec<_> = {
            let state = self.state.lock().unwrap();
            state
                .items
                .iter()
                .filter(|e| match e.status() {
                    Status::Queued => true,
                    Status::Active => {
                        e.control.requested() != Some(Interruption::Pause) || e.resume_after_stop
                    }
                    _ => false,
                })
                .map(|e| e.info.id)
                .collect()
        };
        ids.into_iter().filter(|id| self.cancel(*id)).collect()
    }

    /// `Failed`/`Cancelled` → `Queued`, behind the waiting items. An item
    /// with a partial file of its own continues it.
    pub fn retry(self: &Arc<Self>, id: TransferId) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.position(id) else { return false };
        let entry = &state.items[index];
        // While its partial file is being deleted, a retry could write
        // into a file that is about to vanish.
        if !matches!(entry.status(), Status::Failed | Status::Cancelled) || entry.cleaning {
            return false;
        }
        self.requeue(&mut state, index);
        self.start_worker(&mut state);
        true
    }

    /// Pause every `Queued` and `Active` item; returns those it paused.
    pub fn pause_all(self: &Arc<Self>) -> Vec<TransferId> {
        let ids: Vec<_> = self.state.lock().unwrap().items.iter().map(|e| e.info.id).collect();
        ids.into_iter().filter(|id| self.pause(*id)).collect()
    }

    /// Resume every `Paused` item, in list order; returns those it resumed.
    pub fn resume_all(self: &Arc<Self>) -> Vec<TransferId> {
        let ids: Vec<_> = self.state.lock().unwrap().items.iter().map(|e| e.info.id).collect();
        ids.into_iter().filter(|id| self.resume(*id)).collect()
    }

    /// Remove one finished item (`Completed`, `Skipped`, `Failed`,
    /// `Cancelled`). Running, waiting and paused items stay.
    pub fn remove(self: &Arc<Self>, id: TransferId) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.position(id) else { return false };
        if !matches!(
            state.items[index].status(),
            Status::Completed | Status::Skipped | Status::Failed | Status::Cancelled
        ) {
            return false;
        }
        state.items.remove(index);
        self.observer.item_removed(id);
        self.drain_if_done(&mut state);
        true
    }

    /// Remove `Completed` and `Skipped` items (end of a round).
    pub fn clear_succeeded(&self) -> Vec<TransferId> {
        self.remove_where(|e| matches!(e.status(), Status::Completed | Status::Skipped))
    }

    /// Remove every finished item: `Completed`, `Skipped`, `Failed` and
    /// `Cancelled`.
    pub fn clear_finished(&self) -> Vec<TransferId> {
        self.remove_where(|e| {
            matches!(e.status(), Status::Completed | Status::Skipped | Status::Failed | Status::Cancelled)
        })
    }

    /// Remove `Paused`, `Failed` and `Cancelled` items, for a disconnect.
    /// Their partial files stay. Running items go on; one that is stopping
    /// is removed once it stopped, unless it was resumed meanwhile.
    pub fn discard_inactive(&self) -> Vec<TransferId> {
        let mut state = self.state.lock().unwrap();
        for entry in state.items.iter_mut() {
            if entry.status() == Status::Active && entry.control.requested().is_some() && !entry.resume_after_stop {
                entry.discard_when_stopped = true;
            }
        }
        drop(state);
        self.remove_where(|e| matches!(e.status(), Status::Paused | Status::Failed | Status::Cancelled))
    }

    fn remove_where(&self, remove: impl Fn(&Entry) -> bool) -> Vec<TransferId> {
        let mut state = self.state.lock().unwrap();
        let (gone, keep): (Vec<_>, Vec<_>) = state.items.drain(..).partition(|e| remove(e));
        state.items = keep;
        let ids = gone
            .into_iter()
            .map(|e| {
                self.observer.item_removed(e.info.id);
                e.info.id
            })
            .collect();
        self.drain_if_done(&mut state);
        ids
    }

    /// Something is `Queued` or `Active`. Paused items do not count.
    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .items
            .iter()
            .any(|e| matches!(e.status(), Status::Queued | Status::Active))
    }

    async fn run(self: Arc<Self>) {
        loop {
            let cleanup = {
                let mut state = self.state.lock().unwrap();
                (!state.cleaning.is_empty()).then(|| state.cleaning.remove(0))
            };
            if let Some((id, written)) = cleanup {
                self.clean_up_cancelled(id, written).await;
                continue;
            }
            let next = {
                let mut state = self.state.lock().unwrap();
                if !state.cleaning.is_empty() {
                    continue;
                }
                match state.items.iter_mut().find(|e| e.status() == Status::Queued) {
                    Some(entry) => {
                        entry.set_status(Status::Active);
                        let id = entry.info.id;
                        self.observer.status_changed(id, Status::Active, None);
                        Some((id, entry.info.request.clone(), entry.control.clone()))
                    }
                    None => {
                        state.running = false;
                        // Under the lock: a round started by a concurrent
                        // enqueue can only report after this one ended.
                        self.drain_if_done(&mut state);
                        self.arm_idle_timer(&mut state);
                        None
                    }
                }
            };
            let Some((id, request, control)) = next else { return };
            let outcome = match self.process(id, &request, &control).await {
                Ok(true) => Outcome::Done(Status::Completed, None),
                Ok(false) => Outcome::Done(
                    Status::Skipped,
                    // Only the check before the first write skips such an item.
                    matches!(request.overwrite, Some(Overwrite::IfUnchanged { .. })).then(|| REMOTE_CHANGED.to_string()),
                ),
                // The control decides: a cancel overrides a pause the
                // transfer may have stopped for.
                Err(ProtocolError::Interrupted(_)) => match control.requested() {
                    Some(Interruption::Cancel) => Outcome::Done(Status::Cancelled, self.delete_partial(id).await),
                    _ => {
                        self.record_stop(id).await;
                        Outcome::Paused
                    }
                },
                Err(e) => {
                    self.record_stop(id).await;
                    Outcome::Done(Status::Failed, Some(e.to_string()))
                }
            };
            self.finish(id, &request, outcome);
        }
    }

    /// Record how the item's transfer ended and report it.
    fn finish(&self, id: TransferId, request: &TransferRequest, outcome: Outcome) {
        let mut state = self.state.lock().unwrap();
        let Some(index) = state.position(id) else { return };
        let (status, error) = match outcome {
            Outcome::Paused if state.items[index].resume_after_stop => {
                self.requeue(&mut state, index);
                return;
            }
            Outcome::Paused => (Status::Paused, None),
            Outcome::Done(status, error) => (status, error),
        };
        let entry = &mut state.items[index];
        entry.set_status(status);
        let discard = entry.discard_when_stopped && matches!(status, Status::Paused | Status::Failed | Status::Cancelled);
        match (status, request.direction) {
            (Status::Completed, Direction::Upload) => state.round.uploads_completed += 1,
            (Status::Completed, Direction::Download) => state.round.downloads_completed += 1,
            (Status::Failed, _) => state.round.failed += 1,
            _ => {}
        }
        if status == Status::Completed {
            state.round.last_completed = Some((request.filename.clone(), request.direction));
        }
        self.observer.status_changed(id, status, error);
        if discard {
            state.items.remove(index);
            self.observer.item_removed(id);
        }
    }

    /// End the round if it is open, the worker stopped and nothing is
    /// `Queued`, `Active` or `Paused`: report it once and forget the
    /// remembered conflict answer.
    fn drain_if_done(&self, state: &mut State) {
        let busy = state
            .items
            .iter()
            .any(|e| matches!(e.status(), Status::Queued | Status::Active | Status::Paused));
        if state.running || !state.round_open || busy {
            return;
        }
        state.round_open = false;
        state.policy = None;
        self.observer.queue_drained(std::mem::take(&mut state.round));
    }

    /// Start the timer that closes the transfer connection, replacing one
    /// that runs.
    fn arm_idle_timer(self: &Arc<Self>, state: &mut State) {
        let timer = self.rt.spawn(close_when_idle(Arc::downgrade(self)));
        if let Some(old) = state.idle_timer.replace(timer.abort_handle()) {
            old.abort();
        }
    }

    /// Remember what the destination looks like now that the item stopped
    /// writing, so a later resume or cancel can tell whether someone else
    /// wrote it. Uses the transfer connection only if it is still open; a
    /// remote destination that cannot be checked stays unknown (then only
    /// a write by another item of this queue takes the file away).
    async fn record_stop(&self, id: TransferId) {
        let written = {
            let mut state = self.state.lock().unwrap();
            let Some(written) = state.entry(id).and_then(|e| e.written.clone()) else { return };
            // Stopped before writing this time: the last stop still tells.
            if written.after_stop.is_some() {
                return;
            }
            written
        };
        let conn = self.transfer_conn.lock().await.clone().filter(|c| c.is_connected());
        let now = match (written.direction, conn) {
            (Direction::Download, _) => Some(local_fingerprint(&written.local_path)),
            (Direction::Upload, Some(conn)) => remote_fingerprint(&conn, &written.remote_path).await.ok(),
            (Direction::Upload, None) => None,
        };
        if let Some(entry) = self.state.lock().unwrap().entry(id) {
            if let Some(written) = entry.written.as_mut() {
                written.after_stop = now;
            }
        }
    }

    /// Delete the partial file of a cancelled item that was not running.
    /// `written` is the item's destination when it was cancelled. Runs in
    /// the worker; a delete that hangs is bounded by the protocol's own
    /// network timeouts, like any other call on the transfer connection.
    async fn clean_up_cancelled(&self, id: TransferId, written: Written) {
        let result = self.delete_written(&written).await;
        let overwritten = written.was_overwritten();
        let mut state = self.state.lock().unwrap();
        // Another cleanup of the same item may be queued (cancelled again
        // after a retry); only the last one ends the cleaning.
        let pending = state.cleaning.iter().any(|(other, _)| *other == id);
        if let Some(entry) = state.entry(id) {
            if !pending {
                entry.cleaning = false;
            }
            match result {
                Ok(deleted) => {
                    entry.forget_destination();
                    if deleted && overwritten && entry.status() == Status::Cancelled {
                        self.observer.status_changed(id, Status::Cancelled, Some(OVERWRITTEN_FILE_REMOVED.into()));
                    }
                }
                Err(error) if entry.status() == Status::Cancelled => {
                    self.observer.status_changed(id, Status::Cancelled, Some(error));
                }
                Err(_) => {}
            }
        }
    }

    /// Delete the destination the running item wrote to. `None` when it is
    /// gone or not the item's, [`OVERWRITTEN_FILE_REMOVED`] when it deleted
    /// a file that was there before, else the error.
    async fn delete_partial(&self, id: TransferId) -> Option<String> {
        let written = {
            let mut state = self.state.lock().unwrap();
            state.entry(id)?.written.clone()?
        };
        match self.delete_written(&written).await {
            Ok(deleted) => {
                if let Some(entry) = self.state.lock().unwrap().entry(id) {
                    entry.forget_destination();
                }
                (deleted && written.was_overwritten()).then(|| OVERWRITTEN_FILE_REMOVED.to_string())
            }
            Err(error) => Some(error),
        }
    }

    /// Delete `written` if it still holds the item's own partial file. A
    /// file someone else wrote, or the untouched file that was there
    /// before, stays. `Ok` means nothing of the item's is left there;
    /// `Ok(true)` that this call removed the file.
    async fn delete_written(&self, written: &Written) -> Result<bool, String> {
        // Without knowing the file before the first write it may still be
        // the user's old one: never delete it. A file the item continued
        // (conflict answer `Resume`) was not created by it: it stays, with
        // what the item appended, and can be continued again later.
        if written.before.is_none() || written.continued {
            return Ok(false);
        }
        match written.direction {
            Direction::Download => {
                let current = local_fingerprint(&written.local_path);
                if current.is_none() || written.owner(current) != Owner::Item {
                    return Ok(false);
                }
                match std::fs::remove_file(&written.local_path) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(e.to_string()),
                }
            }
            Direction::Upload => self.delete_remote(written).await.map_err(|e| e.to_string()),
        }
    }

    /// `delete_written` for an upload, over the transfer connection. A
    /// file that is already gone counts as deleted (`Ok(false)` if it was
    /// gone before the delete).
    async fn delete_remote(&self, written: &Written) -> Result<bool, ProtocolError> {
        let path = &written.remote_path;
        let conn = self.transfer_connection().await?;
        let current = match remote_fingerprint(&conn, path).await {
            Ok(current) => current,
            Err(e) => {
                self.note_failure(&conn, &e).await;
                return Err(e);
            }
        };
        if current.is_none() || written.owner(current) != Owner::Item {
            return Ok(false);
        }
        let Err(error) = conn.delete(path).await else { return Ok(true) };
        self.note_failure(&conn, &error).await;
        match remote_fingerprint(&conn, path).await {
            Ok(None) => Ok(true),
            _ => Err(error),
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

    /// Close the transfer connection unless the queue works again.
    async fn close_idle_connection(&self) {
        // Holding the slot keeps a new round from picking up the
        // connection while it is closed; that round opens a new one.
        let mut slot = self.transfer_conn.lock().await;
        if self.state.lock().unwrap().running {
            return;
        }
        if let Some(conn) = slot.take() {
            if let Err(e) = conn.disconnect().await {
                log::debug!("Closing the idle transfer connection failed: {e}");
            }
        }
    }

    /// Conflict check (or resume) and transfer. `Ok(false)` = skipped.
    async fn process(
        &self,
        id: TransferId,
        request: &TransferRequest,
        control: &TransferControl,
    ) -> Result<bool, ProtocolError> {
        if let Some(interruption) = control.requested() {
            return Err(ProtocolError::Interrupted(interruption));
        }
        let conn = self.transfer_connection().await?;
        let direction = request.direction;
        let prepared = {
            let (written, started) = {
                let mut state = self.state.lock().unwrap();
                state.entry(id).map(|e| (e.written.clone(), e.source_stamp)).unwrap_or_default()
            };
            let prepared = match written {
                Some(written) => self.prepare_resume(&conn, id, request, written, started).await,
                None => self.prepare_fresh(&conn, request).await,
            };
            let prepared = match prepared {
                Ok(Some(prepared)) => prepared,
                Ok(None) => return Ok(false),
                Err(e) => {
                    self.note_failure(&conn, &e).await;
                    return Err(e);
                }
            };

            // Checked under the lock that records the write, so a pause
            // before this point never touches the destination.
            let mut state = self.state.lock().unwrap();
            if let Some(interruption) = control.requested() {
                return Err(ProtocolError::Interrupted(interruption));
            }
            let path = dest_path(direction, &prepared.local_path, &prepared.remote_path);
            // From now on the file is this item's: no other item may
            // continue or delete it, not even a cleanup queued meanwhile.
            let same_path = |w: &Written| w.direction == direction && w.path() == path;
            for other in state.items.iter_mut().filter(|e| e.info.id != id) {
                if other.written.as_ref().is_some_and(same_path) {
                    other.forget_destination();
                }
            }
            let dropped: Vec<_> = state.cleaning.iter().filter(|(_, w)| same_path(w)).map(|(other, _)| *other).collect();
            state.cleaning.retain(|(_, w)| !same_path(w));
            for other in dropped {
                if let Some(entry) = state.entry(other) {
                    entry.cleaning = false;
                }
            }
            if let Some(entry) = state.entry(id) {
                entry.written = Some(Written {
                    direction,
                    local_path: prepared.local_path.clone(),
                    remote_path: prepared.remote_path.clone(),
                    before: prepared.before,
                    after_stop: None,
                    confirmed: prepared.offset,
                    continued: prepared.continued,
                });
                // The source this write starts from. A resume of the
                // item's own file only goes ahead while the source still
                // equals the stamp of its start, so this changes nothing
                // then; a start from zero or a continued file the user had
                // records it.
                entry.source_stamp = prepared.stamp;
            }
            prepared
        };

        let (tx, rx) = async_channel::unbounded::<TransferProgress>();
        let observer = self.observer.clone();
        let forward = runtime().spawn(async move {
            let mut last = None;
            let mut meter = RateMeter::new();
            while let Ok(p) = rx.recv().await {
                let rate = meter.sample(tokio::time::Instant::now(), p.bytes_transferred);
                observer.progress(id, p.bytes_transferred, p.total_bytes, rate);
                last = Some(p.bytes_transferred);
            }
            last
        });
        let Prepared { local_path, remote_path, offset, .. } = prepared;
        let result = match direction {
            Direction::Upload => conn.upload(&local_path, &remote_path, offset, Some(tx), control.clone()).await,
            Direction::Download => conn.download(&remote_path, &local_path, offset, Some(tx), control.clone()).await,
        };
        // All progress events arrive before the final status.
        if let Ok(Some(last)) = forward.await {
            if let Some(written) = self.state.lock().unwrap().entry(id).and_then(|e| e.written.as_mut()) {
                written.confirmed = last;
            }
        }
        if let Err(e) = &result {
            self.note_failure(&conn, e).await;
        }
        result.map(|()| true)
    }

    /// First start: ask about an existing destination. `None` = skip.
    async fn prepare_fresh(&self, conn: &ConnectionHandle, request: &TransferRequest) -> Result<Option<Prepared>, ProtocolError> {
        let mut local_path = request.local_path.clone();
        let mut remote_path = request.remote_path.clone();
        let mut offset = 0;
        let existing = self.existing_destination(conn, request).await?;
        let stamp = self.source_info(conn, request).await;
        // What the destination is before the first write.
        let mut before = match existing {
            None => Some(None),
            Some((Some(size), modified)) => Some(Some((size, modified))),
            Some((None, _)) => None,
        };
        if let Some(Overwrite::IfUnchanged { size, modified }) = request.overwrite {
            if existing != Some((Some(size), modified)) {
                return Ok(None);
            }
        }
        if let Some((dest_size, dest_modified)) = existing {
            let (source_size, source_modified) = stamp.unwrap_or((0, None));
            let remembered = self.state.lock().unwrap().policy;
            let action = match remembered {
                _ if request.overwrite.is_some() => ConflictAction::Overwrite,
                Some(action) => action,
                None => match self.resolver.resolve(&request.filename, source_size, dest_size).await {
                    Some(resolution) => {
                        if resolution.apply_to_queue {
                            self.state.lock().unwrap().policy = Some(resolution.action);
                        }
                        resolution.action
                    }
                    None => ConflictAction::Skip,
                },
            };
            let dest = dest_path(request.direction, &local_path, &remote_path);
            let (proceed, new_dest) =
                should_transfer(action, source_size, source_modified, dest_size, dest_modified, &dest);
            if !proceed {
                return Ok(None);
            }
            if action == ConflictAction::Resume {
                // Checked here as well, whatever the frontend offered, and
                // per file under a remembered answer: when continuing is
                // not safe the file is overwritten.
                offset = resume_offset(source_size, source_modified, dest_size, dest_modified).unwrap_or(0);
            }
            if new_dest != dest {
                // A free name: nothing is there yet.
                before = Some(None);
            }
            match request.direction {
                Direction::Upload => remote_path = new_dest,
                Direction::Download => local_path = PathBuf::from(new_dest),
            }
        }
        Ok(Some(Prepared { local_path, remote_path, offset, stamp, before, continued: offset > 0 }))
    }

    /// Restart of an item that wrote its destination: continue at the
    /// destination's size, or start over when the destination is missing,
    /// not smaller than the source, or the source changed since the start
    /// (`started`). A destination someone else wrote since the item stopped
    /// is not the item's any more: then it starts like a new item, with the
    /// conflict check. One the item never got to write is overwritten,
    /// unless the item was continuing it: then it is continued again.
    async fn prepare_resume(
        &self,
        conn: &ConnectionHandle,
        id: TransferId,
        request: &TransferRequest,
        written: Written,
        started: Option<Stamp>,
    ) -> Result<Option<Prepared>, ProtocolError> {
        let current = match request.direction {
            Direction::Download => Some(local_fingerprint(&written.local_path)),
            Direction::Upload => match remote_fingerprint(conn, &written.remote_path).await {
                Ok(current) => Some(current),
                Err(e) if is_connection_error(&e) => return Err(e),
                // Unknown: start over rather than guess.
                Err(_) => None,
            },
        };
        let stamp = self.source_info(conn, request).await;
        let offset = match current {
            None => 0,
            Some(current) => match written.owner(current) {
                Owner::Foreign => {
                    if let Some(entry) = self.state.lock().unwrap().entry(id) {
                        entry.forget_destination();
                    }
                    return self.prepare_fresh(conn, request).await;
                }
                // The item was about to replace this file.
                Owner::Untouched if !written.continued => 0,
                // Without knowing the file before the first write it may
                // still be the user's old one: never append to it.
                Owner::Item if written.before.is_none() => 0,
                // The item's partial file, or (continued) the file the
                // user chose to continue, as the item found it.
                Owner::Item | Owner::Untouched => match (current, stamp, started) {
                    (Some((dest, _)), Some(now), Some(then)) if now == then && dest < now.0 => dest,
                    _ => 0,
                },
            },
        };
        Ok(Some(Prepared {
            local_path: written.local_path,
            remote_path: written.remote_path,
            offset,
            stamp,
            before: written.before,
            continued: offset > 0 && written.continued,
        }))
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

    /// Size and modification time of the source, `None` if unknown.
    async fn source_info(&self, conn: &ConnectionHandle, request: &TransferRequest) -> Option<Stamp> {
        match request.direction {
            Direction::Upload => local_file_info(&request.local_path),
            Direction::Download => match conn.list_dir(remote_parent(&request.remote_path)).await {
                Ok(entries) => remote_file_exists(&entries, &request.filename).map(|e| (e.size, e.modified)),
                Err(_) => None,
            },
        }
    }
}

/// A transfer about to start.
struct Prepared {
    local_path: PathBuf,
    remote_path: String,
    offset: u64,
    /// The source now.
    stamp: Option<Stamp>,
    /// The destination before the item's first write (see `Written`).
    before: Option<Fingerprint>,
    /// `offset` continues the file the user had (see `Written`).
    continued: bool,
}

/// A local destination's fingerprint.
fn local_fingerprint(path: &std::path::Path) -> Fingerprint {
    if path.is_file() {
        local_file_info(path)
    } else {
        None
    }
}

/// A remote destination's fingerprint, from its folder's listing.
async fn remote_fingerprint(conn: &ConnectionHandle, path: &str) -> Result<Fingerprint, ProtocolError> {
    let entries = conn.list_dir(remote_parent(path)).await?;
    Ok(remote_file_exists(&entries, remote_name(path)).map(|e| (e.size, e.modified)))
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

fn remote_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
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
    use crate::protocol::Protocol;
    use crate::transfer::{ConflictAction, ConflictResolution, Direction, Overwrite, Status, TransferId, TransferRequest};

    const FUTURE: i64 = 4_102_444_800; // 2100-01-01

    #[derive(Debug, Clone, PartialEq)]
    enum Event {
        Added(TransferId, String),
        Status(TransferId, Status, Option<String>),
        Progress(TransferId, u64),
        Removed(TransferId),
    }

    struct RecordingObserver {
        events: Mutex<Vec<Event>>,
        /// `bytes_per_second` of every progress event, in order.
        rates: Mutex<Vec<(TransferId, Option<u64>)>>,
        drained: Mutex<mpsc::Sender<QueueSummary>>,
    }

    impl TransferObserver for RecordingObserver {
        fn item_added(&self, info: TransferInfo) {
            self.events.lock().unwrap().push(Event::Added(info.id, info.request.filename));
        }
        fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
            self.events.lock().unwrap().push(Event::Status(id, status, error));
        }
        fn progress(&self, id: TransferId, bytes_transferred: u64, _total: Option<u64>, bytes_per_second: Option<u64>) {
            self.events.lock().unwrap().push(Event::Progress(id, bytes_transferred));
            self.rates.lock().unwrap().push((id, bytes_per_second));
        }
        fn queue_drained(&self, summary: QueueSummary) {
            let _ = self.drained.lock().unwrap().send(summary);
        }
        fn item_removed(&self, id: TransferId) {
            self.events.lock().unwrap().push(Event::Removed(id));
        }
    }

    impl RecordingObserver {
        fn final_status(&self, id: TransferId) -> Option<(Status, Option<String>)> {
            self.events.lock().unwrap().iter().rev().find_map(|e| match e {
                Event::Status(i, s, err) if *i == id && *s != Status::Active => Some((*s, err.clone())),
                _ => None,
            })
        }
        /// Wait until `check` holds for the events so far.
        fn wait_for(&self, what: &str, check: impl Fn(&[Event]) -> bool) {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !check(&self.events.lock().unwrap()) {
                assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        /// Wait until `id` reported progress beyond the start.
        fn wait_progress(&self, id: TransferId) {
            self.wait_for("progress", |events| events.iter().any(|e| matches!(e, Event::Progress(i, b) if *i == id && *b > 0)));
        }
        /// Status events of `id`, in order.
        fn statuses(&self, id: TransferId) -> Vec<Status> {
            self.events.lock().unwrap().iter().filter_map(|e| match e {
                Event::Status(i, s, _) if *i == id => Some(*s),
                _ => None,
            }).collect()
        }
        /// The first progress event of `id` after its `n`-th (0-based) start.
        fn first_progress_after_start(&self, id: TransferId, n: usize) -> Option<u64> {
            let events = self.events.lock().unwrap();
            let start = events.iter().enumerate().filter(|(_, e)| matches!(e, Event::Status(i, Status::Active, _) if *i == id)).nth(n)?.0;
            events[start..].iter().find_map(|e| match e {
                Event::Progress(i, b) if *i == id => Some(*b),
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
        /// `(filename, source_size, dest_size)` of every question.
        asked: Mutex<Vec<(String, u64, Option<u64>)>>,
        gate: Option<Arc<tokio::sync::Notify>>,
    }

    #[async_trait::async_trait]
    impl ConflictResolver for ScriptedResolver {
        async fn resolve(&self, filename: &str, source_size: u64, dest_size: Option<u64>) -> Option<ConflictResolution> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.asked.lock().unwrap().push((filename.into(), source_size, dest_size));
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
        let observer = Arc::new(RecordingObserver { events: Mutex::new(Vec::new()), rates: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let resolver = Arc::new(ScriptedResolver { answers: Mutex::new(answers.into()), calls: AtomicUsize::new(0), asked: Mutex::new(Vec::new()), gate });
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
            TransferRequest { filename: name.into(), local_path: self.local_file(name, data), remote_path: format!("/srv/{name}"), direction: Direction::Upload, overwrite: None }
        }
        fn download(&self, name: &str) -> TransferRequest {
            TransferRequest { filename: name.into(), local_path: self.local.join(name), remote_path: format!("/srv/{name}"), direction: Direction::Download, overwrite: None }
        }
        /// Wait until the worker stopped with nothing Queued or Active
        /// (a round that rests on paused items does not drain).
        fn wait_resting(&self) {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while self.queue.state.lock().unwrap().running || self.queue.is_running() {
                assert!(std::time::Instant::now() < deadline, "queue did not come to rest");
                std::thread::sleep(Duration::from_millis(2));
            }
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

    /// The (size, modified) the server shows for `/srv/<name>`.
    fn server_stamp(f: &Fixture, name: &str) -> (u64, Option<i64>) {
        let entries = runtime().block_on(f.server.handle().list_dir("/srv")).unwrap();
        let e = entries.iter().find(|e| e.name == name).expect("file listed");
        (e.size, e.modified)
    }

    fn with_overwrite(mut request: TransferRequest, overwrite: Overwrite) -> TransferRequest {
        request.overwrite = Some(overwrite);
        request
    }

    #[test]
    fn overwrite_always_skips_resolver() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 5), vec![], None);
        let ids = f.queue.enqueue(vec![with_overwrite(f.upload("a.txt", b"new"), Overwrite::Always)]);
        f.wait_drained();

        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"new"[..]));
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn overwrite_if_unchanged_uploads_when_stamp_matches() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 5), vec![], None);
        let (size, modified) = server_stamp(&f, "a.txt");
        let ids = f.queue.enqueue(vec![with_overwrite(f.upload("a.txt", b"new"), Overwrite::IfUnchanged { size, modified })]);
        f.wait_drained();

        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"new"[..]));
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn overwrite_if_unchanged_skips_on_foreign_change() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 5), vec![], None);
        let (size, modified) = server_stamp(&f, "a.txt");
        f.server.set_file("/srv/a.txt", b"other!", 9);
        let ids = f.queue.enqueue(vec![with_overwrite(f.upload("a.txt", b"new"), Overwrite::IfUnchanged { size, modified })]);
        f.wait_drained();

        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Skipped, Some(REMOTE_CHANGED.into()))));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"other!"[..]));
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn overwrite_if_unchanged_skips_when_file_vanished() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 5), vec![], None);
        let (size, modified) = server_stamp(&f, "a.txt");
        f.server.remove_file("/srv/a.txt");
        let ids = f.queue.enqueue(vec![with_overwrite(f.upload("a.txt", b"new"), Overwrite::IfUnchanged { size, modified })]);
        f.wait_drained();

        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Skipped, Some(REMOTE_CHANGED.into()))));
        assert_eq!(f.server.file("/srv/a.txt"), None);
    }

    #[test]
    fn overwrite_ignores_remembered_policy() {
        let f = fixture(
            MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 5).with_file("/srv/b.txt", b"old", 5),
            vec![answer(ConflictAction::Skip, true)],
            None,
        );
        let first = f.queue.enqueue(vec![f.upload("a.txt", b"new")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(first[0]), Some((Status::Skipped, None)));

        let second = f.queue.enqueue(vec![with_overwrite(f.upload("b.txt", b"new"), Overwrite::Always)]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(second[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/b.txt").as_deref(), Some(&b"new"[..]));
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn processes_in_order_and_reports_summary() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/d.txt", b"dl", 1), vec![], None);
        let download = TransferRequest { filename: "d.txt".into(), local_path: f.local.join("d.txt"), remote_path: "/srv/d.txt".into(), direction: Direction::Download, overwrite: None };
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

    /// A source of `len` bytes that tells every position apart.
    fn source_data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn conflict_resume_appends() {
        let data = source_data(10_000);
        // Upload: the server holds the first 4000 bytes, written after the
        // local source (which is written now).
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/up.bin", &data[..4000], FUTURE).with_file("/srv/down.bin", &data, 1);
        let f = fixture(server, vec![answer(ConflictAction::Resume, false), answer(ConflictAction::Resume, false)], None);
        // Download: the local file holds the first 3000 bytes, written now,
        // after the remote source (mtime 1).
        f.local_file("down.bin", &data[..3000]);
        let ids = f.queue.enqueue(vec![f.upload("up.bin", &data), f.download("down.bin")]);
        f.wait_drained();

        for id in &ids {
            assert_eq!(f.observer.final_status(*id), Some((Status::Completed, None)));
        }
        assert_eq!(f.server.file("/srv/up.bin").as_deref(), Some(&data[..]));
        assert_eq!(std::fs::read(f.local.join("down.bin")).unwrap(), data);
        // Continued, not sent again: progress starts at the existing size.
        assert_eq!(f.observer.first_progress_after_start(ids[0], 0), Some(4000));
        assert_eq!(f.observer.first_progress_after_start(ids[1], 0), Some(3000));
        let asked = f.resolver.asked.lock().unwrap().clone();
        assert_eq!(asked, vec![("up.bin".into(), 10_000, Some(4000)), ("down.bin".into(), 10_000, Some(3000))]);
    }

    #[test]
    fn conflict_resume_for_all_overwrites_older_partial() {
        let data = source_data(10_000);
        // new.bin: a partial copy, newer than the source: continued.
        // old.bin: smaller but older than the source, i.e. an old version
        // whose bytes differ: continuing it would give a wrong file.
        let server = MemoryProtocol::new()
            .with_dir("/srv")
            .with_file("/srv/new.bin", &data[..4000], FUTURE)
            .with_file("/srv/old.bin", &vec![0xAA; 4000], 1);
        let f = fixture(server, vec![answer(ConflictAction::Resume, true)], None);
        let ids = f.queue.enqueue(vec![f.upload("new.bin", &data), f.upload("old.bin", &data)]);
        f.wait_drained();

        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1, "the answer counts for the whole round");
        for id in &ids {
            assert_eq!(f.observer.final_status(*id), Some((Status::Completed, None)));
        }
        assert_eq!(f.server.file("/srv/new.bin").as_deref(), Some(&data[..]));
        assert_eq!(f.server.file("/srv/old.bin").as_deref(), Some(&data[..]));
        assert_eq!(f.observer.first_progress_after_start(ids[0], 0), Some(4000));
        assert_eq!(f.observer.first_progress_after_start(ids[1], 0), Some(0), "the older file is overwritten from the start");
    }

    #[test]
    fn progress_reports_speed() {
        // 64 steps of 4 KB at 30 ms: about 2 s.
        let server = MemoryProtocol::new().with_dir("/srv");
        server.set_chunk_delay(Duration::from_millis(30));
        let f = fixture(server, vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &vec![1u8; 256 * 1024])]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));

        let rates = f.observer.rates.lock().unwrap().clone();
        assert!(rates.iter().all(|(id, _)| *id == ids[0]));
        assert_eq!(rates.first().map(|r| r.1), Some(None), "no speed at the start");
        let speeds: Vec<u64> = rates.iter().filter_map(|r| r.1).collect();
        assert!(!speeds.is_empty(), "a speed after more than a second: {rates:?}");
        // At most 4 KB per 30 ms, about 136 KB/s; never more than the size.
        assert!(speeds.iter().all(|s| *s > 0 && *s < 256 * 1024), "{speeds:?}");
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
        let request = TransferRequest { filename: "d.txt".into(), local_path: f.local.join("missing/d.txt"), remote_path: "/srv/d.txt".into(), direction: Direction::Download, overwrite: None };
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
            Direction::Download => TransferRequest { filename: "d.txt".into(), local_path: f.local.join("d.txt"), remote_path: "/srv/d.txt".into(), direction, overwrite: None },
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
        let missing = TransferRequest { filename: "x.txt".into(), local_path: f.local.join("x.txt"), remote_path: "/srv/x.txt".into(), direction: Direction::Download, overwrite: None };
        let ids = f.queue.enqueue(vec![missing, f.upload("a.txt", b"1")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        assert_eq!(f.observer.final_status(ids[1]).map(|s| s.0), Some(Status::Completed));
        assert_eq!(f.server.connect_count(), 2, "the check found the connection alive");
    }

    /// 512 KB in 4 KB steps at 10 ms: about 1.3 s, long enough to interrupt.
    const BIG: usize = 512 * 1024;

    fn slow_server() -> MemoryProtocol {
        let server = MemoryProtocol::new().with_dir("/srv");
        server.set_chunk_delay(Duration::from_millis(10));
        server
    }

    fn pattern(len: usize, seed: u8) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8 ^ seed).collect()
    }

    #[test]
    fn pause_active_then_resume_continues_at_offset() {
        let data = pattern(BIG, 7);
        let f = fixture(slow_server().with_file("/srv/big.bin", &data, 1), vec![], None);
        let ids = f.queue.enqueue(vec![f.download("big.bin")]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Paused));
        let partial = std::fs::metadata(f.local.join("big.bin")).unwrap().len();
        assert!(partial > 0 && partial < BIG as u64, "partial file of {partial} bytes");

        assert!(f.queue.resume(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(std::fs::read(f.local.join("big.bin")).unwrap(), data);
        let first = f.observer.first_progress_after_start(ids[0], 1).expect("progress after resume");
        assert!(first > 0, "resumed transfer started at {first}");
    }

    #[test]
    fn cancel_active_deletes_partial_download() {
        let f = fixture(slow_server().with_file("/srv/big.bin", &pattern(BIG, 1), 1), vec![], None);
        let ids = f.queue.enqueue(vec![f.download("big.bin")]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.cancel(ids[0]));
        let summary = f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Cancelled, None)));
        assert!(!f.local.join("big.bin").exists());
        assert_eq!(summary.failed, 0);
    }

    #[test]
    fn cancel_active_deletes_partial_upload() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 2))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.cancel(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Cancelled, None)));
        assert!(f.server.file("/srv/big.bin").is_none(), "remote partial file is gone");
        assert!(!f.queue.is_running());
    }

    #[test]
    fn cancel_queued_keeps_existing_destination() {
        let server = slow_server().with_file("/srv/b.txt", b"old", 1).with_file("/srv/d.txt", b"remote", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false), answer(ConflictAction::Overwrite, false)], None);
        let existing_local = f.local_file("d.txt", b"local");
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 3)), f.upload("b.txt", b"new"), f.download("d.txt")]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.cancel(ids[1]));
        assert!(f.queue.cancel(ids[2]));
        assert!(!f.queue.cancel(ids[2]), "already cancelled");
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[1]), Some((Status::Cancelled, None)));
        assert_eq!(f.observer.final_status(ids[2]), Some((Status::Cancelled, None)));
        assert_eq!(f.server.file("/srv/b.txt").as_deref(), Some(&b"old"[..]));
        assert_eq!(std::fs::read(existing_local).unwrap(), b"local");
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0, "never asked about a cancelled item");
    }

    #[test]
    fn cancel_paused_deletes_own_partial_file() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 4))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        assert!(f.server.file("/srv/big.bin").is_some(), "paused upload keeps its partial file");
        assert!(f.queue.cancel(ids[0]));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while f.server.file("/srv/big.bin").is_some() {
            assert!(std::time::Instant::now() < deadline, "partial file of the cancelled upload stays");
            std::thread::sleep(Duration::from_millis(5));
        }
        wait_cleaned(&f);
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Cancelled, None)), "a fresh partial file needs no note");
    }

    #[test]
    fn cancel_active_overwrite_reports_removed_existing_file() {
        let f = fixture(slow_server().with_file("/srv/big.bin", &pattern(BIG, 1), 1), vec![answer(ConflictAction::Overwrite, false)], None);
        f.local_file("big.bin", b"old local file");
        let ids = f.queue.enqueue(vec![f.download("big.bin")]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.cancel(ids[0]));
        f.wait_drained();
        assert_eq!(
            f.observer.final_status(ids[0]),
            Some((Status::Cancelled, Some(OVERWRITTEN_FILE_REMOVED.to_string())))
        );
        assert!(!f.local.join("big.bin").exists(), "the damaged file is gone");
    }

    #[test]
    fn cancel_paused_overwrite_reports_removed_existing_file() {
        let server = slow_server().with_file("/srv/big.bin", b"old remote file", 1);
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 4))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        assert!(f.queue.cancel(ids[0]));
        wait_cleaned(&f);
        assert!(f.server.file("/srv/big.bin").is_none(), "the damaged file is gone");
        assert_eq!(
            f.observer.final_status(ids[0]),
            Some((Status::Cancelled, Some(OVERWRITTEN_FILE_REMOVED.to_string())))
        );
    }

    #[test]
    fn quit_keeps_paused_partial_files_and_cancels_running() {
        let f = fixture(slow_server(), vec![], None);
        let paused = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 1))]);
        f.observer.wait_progress(paused[0]);
        assert!(f.queue.pause(paused[0]));
        f.wait_resting();
        let partial = f.server.file("/srv/p.bin").expect("partial file");

        let running = f.queue.enqueue(vec![f.upload("a.bin", &pattern(BIG, 2)), f.upload("q.bin", b"q")]);
        f.observer.wait_progress(running[0]);
        // The quit sequence of the frontends.
        assert_eq!(f.queue.discard_inactive(), paused);
        assert_eq!(f.queue.cancel_running(), running);
        f.wait_drained();
        wait_cleaned(&f);
        assert_eq!(f.server.file("/srv/p.bin"), Some(partial), "the paused item's partial file stays");
        assert!(f.server.file("/srv/a.bin").is_none(), "the running item's partial file is gone");
        assert!(f.server.file("/srv/q.bin").is_none(), "the queued item never started");
        for id in &running {
            assert_eq!(f.observer.final_status(*id).map(|s| s.0), Some(Status::Cancelled));
        }
    }

    #[test]
    fn quit_keeps_partial_file_of_item_stopping_for_pause() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 1))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        // Whether or not the pause has landed yet.
        f.queue.discard_inactive();
        assert!(f.queue.cancel_running().is_empty(), "a pausing item is not cancelled");
        f.wait_resting();
        assert!(f.server.file("/srv/p.bin").is_some(), "the partial file stays");
        assert!(f.queue.state.lock().unwrap().items.is_empty(), "the item is gone");
    }

    #[test]
    fn retry_failed_resumes() {
        let data = pattern(BIG, 5);
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &data)]);
        f.observer.wait_progress(ids[0]);
        f.server.set_offline(true);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        let partial = f.server.file("/srv/big.bin").expect("partial upload").len();
        assert!(partial > 0 && partial < BIG);

        f.server.set_offline(false);
        assert!(f.queue.retry(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/big.bin").unwrap(), data);
        assert!(f.observer.first_progress_after_start(ids[0], 1).unwrap() > 0, "retry continued at the offset");
        assert!(!f.queue.retry(ids[0]), "completed items cannot be retried");
    }

    #[test]
    fn changed_source_restarts_from_zero() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 6))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        // Larger than the partial destination, so only the stamp tells.
        let changed = pattern(BIG + 4096, 9);
        f.local_file("big.bin", &changed);
        assert!(f.queue.resume(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/big.bin").unwrap(), changed);
    }

    #[test]
    fn conflict_resume_then_pause_and_resume_continues() {
        let data = pattern(BIG, 8);
        let f = fixture(slow_server().with_file("/srv/big.bin", &data, 1), vec![answer(ConflictAction::Resume, false)], None);
        // The user's partial copy, newer than the source.
        f.local_file("big.bin", &data[..8192]);
        let ids = f.queue.enqueue(vec![f.download("big.bin")]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Paused));

        assert!(f.queue.resume(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert_eq!(std::fs::read(f.local.join("big.bin")).unwrap(), data);
        assert_eq!(f.observer.first_progress_after_start(ids[0], 0), Some(8192));
        // Paused before or after appending: either way it goes on from
        // what is there, never from zero.
        let first = f.observer.first_progress_after_start(ids[0], 1).expect("progress after resume");
        assert!(first >= 8192, "resumed transfer started at {first}");
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_after_conflict_resume_keeps_file() {
        let data = pattern(BIG, 10);
        let f = fixture(slow_server().with_file("/srv/big.bin", &data, 1), vec![answer(ConflictAction::Resume, false)], None);
        f.local_file("big.bin", &data[..8192]);
        let ids = f.queue.enqueue(vec![f.download("big.bin")]);
        // Wait until the item added bytes of its own.
        f.observer.wait_for("appended bytes", |events| events.iter().any(|e| matches!(e, Event::Progress(i, b) if *i == ids[0] && *b > 8192)));
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        let paused = std::fs::read(f.local.join("big.bin")).unwrap();
        assert!(paused.len() > 8192 && paused.len() < BIG, "partial file of {} bytes", paused.len());

        assert!(f.queue.cancel(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Cancelled, None)));
        // Not created by this transfer: it stays, with what was written.
        assert_eq!(std::fs::read(f.local.join("big.bin")).unwrap(), paused);
        assert_eq!(&paused[..], &data[..paused.len()]);
    }

    #[test]
    fn cancel_active_conflict_resume_keeps_file() {
        let data = pattern(BIG, 11);
        // The user's partial upload on the server, newer than the source.
        let f = fixture(slow_server().with_file("/srv/big.bin", &data[..8192], FUTURE), vec![answer(ConflictAction::Resume, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &data)]);
        f.observer.wait_for("appended bytes", |events| events.iter().any(|e| matches!(e, Event::Progress(i, b) if *i == ids[0] && *b > 8192)));
        assert!(f.queue.cancel(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Cancelled, None)));
        let kept = f.server.file("/srv/big.bin").expect("continued file stays");
        assert!(kept.len() > 8192, "{} bytes", kept.len());
        assert_eq!(&kept[..], &data[..kept.len()]);
    }

    #[test]
    fn continued_file_is_the_users_until_it_grows() {
        let written = |continued| Written {
            direction: Direction::Download,
            local_path: PathBuf::from("/tmp/x"),
            remote_path: "/srv/x".into(),
            before: Some(Some((4000, Some(5)))),
            after_stop: None,
            confirmed: 4000,
            continued,
        };
        // Opened to append, nothing written, but the time changed.
        assert_eq!(written(true).owner(Some((4000, Some(9)))), Owner::Untouched);
        assert_eq!(written(true).owner(Some((4000, Some(5)))), Owner::Untouched);
        let mut grown = written(true);
        grown.confirmed = 6000;
        assert_eq!(grown.owner(Some((6000, Some(9)))), Owner::Item);
        // A file the item replaced is its own as soon as it changed.
        assert_eq!(written(false).owner(Some((4000, Some(9)))), Owner::Item);
        // Gone is not untouched.
        assert_eq!(written(true).owner(None), Owner::Item);
    }

    #[test]
    fn pause_resume_race_runs_once() {
        let data = pattern(BIG, 8);
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("race.bin", &data)]);
        let id = ids[0];
        // Start while it runs, so pauses hit the running transfer, then
        // vary the spacing to land in every phase of stop and restart.
        f.observer.wait_progress(id);
        for i in 0..50u64 {
            assert!(f.queue.pause(id), "pause #{i}");
            assert!(f.queue.resume(id), "resume #{i}");
            std::thread::sleep(Duration::from_millis(i % 4));
        }
        // Drains of rounds that ended while the item was paused for a moment.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while f.observer.final_status(id).map(|s| s.0) != Some(Status::Completed) {
            assert!(std::time::Instant::now() < deadline, "never completed: {:?}", f.observer.statuses(id));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(f.observer.final_status(id), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/race.bin").unwrap(), data);
        let statuses = f.observer.statuses(id);
        assert_eq!(statuses.iter().filter(|s| **s == Status::Completed).count(), 1, "{statuses:?}");
        for pair in statuses.windows(2) {
            assert!(!(pair[0] == Status::Active && pair[1] == Status::Active), "two starts without a stop: {statuses:?}");
        }
        assert!(statuses.iter().filter(|s| **s == Status::Active).count() > 1, "the pauses hit the running transfer: {statuses:?}");
        assert!(!f.queue.is_running());
    }

    #[test]
    fn paused_items_delay_drain() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("a.bin", &pattern(64 * 1024, 1)), f.upload("b.bin", b"b")]);
        assert!(f.queue.pause(ids[1]));
        f.observer.wait_for("a completed", |events| events.iter().any(|e| matches!(e, Event::Status(i, Status::Completed, _) if *i == ids[0])));
        f.wait_resting();
        assert!(f.drained.recv_timeout(Duration::from_millis(300)).is_err(), "drained while an item is paused");
        assert!(!f.queue.is_running());
        assert!(f.server.file("/srv/b.bin").is_none(), "a paused queued item never starts");

        assert!(f.queue.resume(ids[1]));
        let summary = f.wait_drained();
        assert_eq!(summary.uploads_completed, 2, "one round covers both");
        assert_eq!(f.observer.final_status(ids[1]), Some((Status::Completed, None)));
        assert!(f.drained.recv_timeout(Duration::from_millis(300)).is_err(), "drained twice");
    }

    #[test]
    fn discard_inactive_delivers_pending_drain() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("a.bin", &pattern(64 * 1024, 1)), f.upload("p.txt", b"p")]);
        assert!(f.queue.pause(ids[1]));
        f.observer.wait_for("a completed", |events| events.iter().any(|e| matches!(e, Event::Status(i, Status::Completed, _) if *i == ids[0])));
        f.wait_resting();
        assert!(f.drained.recv_timeout(Duration::from_millis(300)).is_err(), "drained while an item is paused");
        assert_eq!(f.queue.discard_inactive(), vec![ids[1]]);
        let summary = f.drained.recv_timeout(Duration::from_secs(2)).expect("pending drain delivered");
        assert_eq!(summary.uploads_completed, 1);
        assert!(f.queue.discard_inactive().is_empty());
        assert!(f.drained.recv_timeout(Duration::from_millis(300)).is_err(), "drained twice");
    }

    #[test]
    fn pause_all_and_resume_all() {
        let f = fixture(slow_server(), vec![], None);
        let files: Vec<_> = (0..3).map(|i| pattern(128 * 1024, i)).collect();
        let ids = f.queue.enqueue(files.iter().enumerate().map(|(i, d)| f.upload(&format!("{i}.bin"), d)).collect());
        f.observer.wait_progress(ids[0]);
        let mut paused = f.queue.pause_all();
        paused.sort_by_key(|i| i.0);
        assert_eq!(paused, ids);
        f.wait_resting();
        for id in &ids {
            assert_eq!(f.observer.final_status(*id).map(|s| s.0), Some(Status::Paused));
        }
        assert!(!f.queue.is_running());
        let mut resumed = f.queue.resume_all();
        resumed.sort_by_key(|i| i.0);
        assert_eq!(resumed, ids);
        let summary = f.wait_drained();
        assert_eq!(summary.uploads_completed, 3);
        for (i, data) in files.iter().enumerate() {
            assert_eq!(f.server.file(&format!("/srv/{i}.bin")).as_ref(), Some(data));
        }
        assert!(f.queue.pause_all().is_empty());
        assert!(f.queue.resume_all().is_empty());
    }

    #[test]
    fn discard_inactive_keeps_partial_files() {
        let f = fixture(slow_server(), vec![], None);
        let paused = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 1))]);
        f.observer.wait_progress(paused[0]);
        assert!(f.queue.pause(paused[0]));
        f.wait_resting();
        let partial = f.server.file("/srv/p.bin").expect("partial file");

        let active = f.queue.enqueue(vec![f.upload("a.bin", &pattern(BIG, 2))]);
        f.observer.wait_progress(active[0]);
        assert_eq!(f.queue.discard_inactive(), paused);
        assert!(f.observer.events.lock().unwrap().contains(&Event::Removed(paused[0])));
        assert!(!f.queue.resume(paused[0]), "a discarded item is gone");
        f.wait_drained();
        assert_eq!(f.observer.final_status(active[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/p.bin"), Some(partial), "the partial file stays");
        assert!(!f.observer.events.lock().unwrap().contains(&Event::Removed(active[0])));
    }

    #[test]
    fn remove_rejects_active() {
        let f = fixture(slow_server(), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("big.bin", &pattern(BIG, 1)), f.upload("q.txt", b"q")]);
        f.observer.wait_progress(ids[0]);
        assert!(!f.queue.remove(ids[0]), "active");
        assert!(!f.queue.remove(ids[1]), "queued");
        assert!(f.queue.pause(ids[1]));
        assert!(!f.queue.remove(ids[1]), "paused");
        assert!(f.queue.cancel(ids[0]));
        f.wait_resting();
        assert!(f.drained.try_recv().is_err(), "the paused item keeps the round open");
        assert!(f.queue.remove(ids[0]));
        assert!(f.observer.events.lock().unwrap().contains(&Event::Removed(ids[0])));
        assert!(!f.queue.remove(ids[0]), "already removed");
    }

    #[test]
    fn clear_succeeded_keeps_failed() {
        let f = fixture(MemoryProtocol::new().with_dir("/srv"), vec![], None);
        let ids = f.queue.enqueue(vec![f.upload("a.txt", b"1"), f.download("missing.txt")]);
        f.wait_drained();
        assert_eq!(f.queue.clear_succeeded(), vec![ids[0]]);
        assert_eq!(f.queue.clear_finished(), vec![ids[1]]);
        let removed: Vec<_> = f.observer.events.lock().unwrap().iter().filter_map(|e| match e {
            Event::Removed(id) => Some(*id),
            _ => None,
        }).collect();
        assert_eq!(removed, ids);
    }

    /// Wait until no cancelled item's partial file is being deleted.
    fn wait_cleaned(f: &Fixture) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while f.queue.state.lock().unwrap().items.iter().any(|e| e.cleaning) {
            assert!(std::time::Instant::now() < deadline, "cleanup did not finish");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn cancel_does_not_delete_file_written_by_other_item() {
        let data = pattern(BIG, 3);
        let f = fixture(slow_server().with_file("/srv/x.bin", &data, 1), vec![answer(ConflictAction::Overwrite, false)], None);
        let a = f.queue.enqueue(vec![f.download("x.bin")]);
        f.observer.wait_progress(a[0]);
        assert!(f.queue.pause(a[0]));
        f.wait_resting();
        // The same file again: it overwrites A's partial file and completes.
        let b = f.queue.enqueue(vec![f.download("x.bin")]);
        f.observer.wait_for("b completed", |events| events.iter().any(|e| matches!(e, Event::Status(i, Status::Completed, _) if *i == b[0])));
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);
        assert!(f.queue.cancel(a[0]));
        f.wait_drained();
        wait_cleaned(&f);
        assert!(std::fs::read(f.local.join("x.bin")).unwrap() == data, "B's file is intact");
    }

    #[test]
    fn resume_after_foreign_write_restarts_fresh() {
        let f = fixture(slow_server(), vec![answer(ConflictAction::Skip, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 4))]);
        f.observer.wait_progress(ids[0]);
        assert!(f.queue.pause(ids[0]));
        f.wait_resting();
        // Someone replaces the partial file meanwhile.
        let _ = f.server.clone().with_file("/srv/p.bin", b"foreign", 5);
        assert!(f.queue.resume(ids[0]));
        f.wait_drained();
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1, "asked like a first start");
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Skipped, None)));
        assert_eq!(f.server.file("/srv/p.bin").as_deref(), Some(&b"foreign"[..]));
    }

    #[test]
    fn retry_after_failure_before_write_starts_from_zero() {
        let data = pattern(64 * 1024, 5);
        let f = fixture(MemoryProtocol::new().with_dir("/srv").with_file("/srv/d.bin", &data, 1), vec![answer(ConflictAction::Overwrite, false)], None);
        let old = f.local_file("d.bin", b"LOCALOLD");
        f.server.fail_next_transfer();
        let ids = f.queue.enqueue(vec![f.download("d.bin")]);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        assert_eq!(std::fs::read(&old).unwrap(), b"LOCALOLD", "nothing was written");
        assert!(f.queue.retry(ids[0]));
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Completed, None)));
        assert!(std::fs::read(&old).unwrap() == data, "started over instead of appending");
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1, "the first answer still holds");
    }

    #[test]
    fn new_transfer_waits_for_cleanup_of_same_path() {
        let server = slow_server();
        server.set_delete_delay(Duration::from_millis(300));
        let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], None);
        let a = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 6))]);
        f.observer.wait_progress(a[0]);
        assert!(f.queue.pause(a[0]));
        f.wait_resting();
        assert!(f.queue.cancel(a[0]));
        assert!(!f.queue.retry(a[0]), "no retry while its partial file is deleted");
        // A new item to the same path must not be deleted by A's cleanup.
        let b = f.queue.enqueue(vec![f.upload("p.bin", b"fresh")]);
        f.wait_drained();
        wait_cleaned(&f);
        assert_eq!(f.observer.final_status(b[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/p.bin").as_deref(), Some(&b"fresh"[..]));
    }

    #[test]
    fn retry_without_stop_fingerprint_detects_foreign_growth() {
        let f = fixture(slow_server(), vec![answer(ConflictAction::Skip, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 7))]);
        f.observer.wait_progress(ids[0]);
        f.server.set_offline(true);
        f.wait_drained();
        assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
        {
            let mut state = f.queue.state.lock().unwrap();
            let written = state.entry(ids[0]).unwrap().written.clone().expect("own partial file");
            assert!(written.after_stop.is_none(), "offline: no fingerprint at the stop");
        }
        // During the outage someone writes a larger file, still smaller than the source.
        let partial = f.server.file("/srv/p.bin").unwrap().len();
        let foreign = pattern(partial + 200 * 1024, 77);
        assert!(foreign.len() < BIG);
        let _ = f.server.clone().with_file("/srv/p.bin", &foreign, 5);
        f.server.set_offline(false);
        assert!(f.queue.retry(ids[0]));
        f.wait_drained();
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1, "asked like a first start");
        assert_eq!(f.observer.final_status(ids[0]), Some((Status::Skipped, None)));
        assert!(f.server.file("/srv/p.bin").unwrap() == foreign, "nothing appended");
    }

    #[test]
    fn unknown_before_never_resumes_or_deletes() {
        /// The listing fails only for the conflict check, so `before` is
        /// unknown while the stop fingerprint is taken: then only the
        /// unknown `before` protects the user's old file.
        fn failed_overwrite(server: MemoryProtocol) -> (Fixture, TransferId) {
            server.set_listing_fails(true);
            server.fail_next_transfer();
            let gate = Arc::new(tokio::sync::Notify::new());
            let f = fixture(server, vec![answer(ConflictAction::Overwrite, false)], Some(gate.clone()));
            let ids = f.queue.enqueue(vec![f.upload("a.txt", b"new content")]);
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while f.resolver.calls.load(Ordering::SeqCst) == 0 {
                assert!(std::time::Instant::now() < deadline, "not asked");
                std::thread::sleep(Duration::from_millis(2));
            }
            f.server.set_listing_fails(false);
            gate.notify_one();
            f.wait_drained();
            assert_eq!(f.observer.final_status(ids[0]).map(|s| s.0), Some(Status::Failed));
            assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"old"[..]));
            let mut state = f.queue.state.lock().unwrap();
            let written = state.entry(ids[0]).unwrap().written.clone().unwrap();
            assert!(written.before.is_none() && written.after_stop.is_some());
            drop(state);
            (f, ids[0])
        }

        // Resume: never appended to the old file.
        let (f, id) = failed_overwrite(MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 1));
        assert!(f.queue.retry(id));
        f.wait_drained();
        assert_eq!(f.observer.final_status(id), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"new content"[..]), "started over");
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1);

        // Cancel: the same item, requeued behind a running one, is cancelled.
        let (f, x) = failed_overwrite(slow_server().with_file("/srv/a.txt", b"old", 1));
        let y = f.queue.enqueue(vec![f.upload("y.bin", &pattern(BIG, 1))]);
        f.observer.wait_progress(y[0]);
        assert!(f.queue.retry(x));
        assert!(f.queue.cancel(x));
        assert!(f.queue.cancel(y[0]));
        f.wait_drained();
        wait_cleaned(&f);
        assert_eq!(f.server.file("/srv/a.txt").as_deref(), Some(&b"old"[..]), "the user's file stays");
    }

    #[test]
    fn cleanup_failure_does_not_block_queue() {
        // Deletes run in the worker. One that fails ends the item
        // `Cancelled` with the error and the worker goes on; one that hangs
        // is bounded by the protocol's own network timeouts, like any other
        // call on the transfer connection.
        let f = fixture(slow_server(), vec![answer(ConflictAction::Overwrite, false)], None);
        let a = f.queue.enqueue(vec![f.upload("p.bin", &pattern(BIG, 2))]);
        f.observer.wait_progress(a[0]);
        assert!(f.queue.pause(a[0]));
        f.wait_resting();
        f.server.set_delete_fails(true);
        assert!(f.queue.cancel(a[0]));
        let b = f.queue.enqueue(vec![f.upload("p.bin", b"fresh")]);
        // The cleanup may end A's round before B starts its own.
        f.observer.wait_for("b completed", |events| events.iter().any(|e| matches!(e, Event::Status(i, Status::Completed, _) if *i == b[0])));
        f.wait_resting();
        let (status, error) = f.observer.final_status(a[0]).unwrap();
        assert_eq!(status, Status::Cancelled);
        assert!(error.is_some(), "the failed delete is reported");
        assert_eq!(f.observer.final_status(b[0]), Some((Status::Completed, None)));
        assert_eq!(f.server.file("/srv/p.bin").as_deref(), Some(&b"fresh"[..]));
        assert!(!f.queue.is_running());
    }

    #[test]
    fn cancel_paused_while_other_transfer_runs_deletes_after() {
        let c_data = pattern(BIG, 11);
        let f = fixture(slow_server(), vec![], None);
        let a = f.queue.enqueue(vec![f.upload("a.bin", &pattern(BIG, 10))]);
        f.observer.wait_progress(a[0]);
        assert!(f.queue.pause(a[0]));
        f.wait_resting();
        let connects = f.server.connect_count();
        let c = f.queue.enqueue(vec![f.upload("c.bin", &c_data)]);
        f.observer.wait_progress(c[0]);
        assert!(f.queue.cancel(a[0]));
        assert!(f.server.file("/srv/a.bin").is_some(), "deleted only after the running transfer");
        f.wait_drained();
        assert_eq!(f.observer.final_status(a[0]), Some((Status::Cancelled, None)));
        assert!(f.server.file("/srv/a.bin").is_none(), "A's own partial file is deleted");
        assert_eq!(f.observer.final_status(c[0]), Some((Status::Completed, None)));
        assert!(f.server.file("/srv/c.bin").unwrap() == c_data);
        assert_eq!(f.server.connect_count(), connects, "C's connection was kept");
    }

    /// An upload fails offline (no stop fingerprint); `grow` bytes are then
    /// added to its partial file by someone else before the retry.
    fn retry_after_offline_failure(grow: usize) -> (Fixture, TransferId, Vec<u8>) {
        let data = pattern(BIG, 12);
        let f = fixture(slow_server(), vec![answer(ConflictAction::Skip, false)], None);
        let ids = f.queue.enqueue(vec![f.upload("p.bin", &data)]);
        f.observer.wait_progress(ids[0]);
        f.server.set_offline(true);
        f.wait_drained();
        let partial = f.server.file("/srv/p.bin").unwrap();
        {
            let mut state = f.queue.state.lock().unwrap();
            let written = state.entry(ids[0]).unwrap().written.clone().unwrap();
            assert!(written.after_stop.is_none());
            assert_eq!(written.confirmed, partial.len() as u64, "the last progress event matches the file");
        }
        let mut grown = partial.clone();
        grown.extend(std::iter::repeat_n(0xee, grow));
        let _ = f.server.clone().with_file("/srv/p.bin", &grown, 5);
        f.server.set_offline(false);
        assert!(f.queue.retry(ids[0]));
        f.wait_drained();
        (f, ids[0], if grow == 0 { data } else { grown })
    }

    #[test]
    fn own_partial_at_confirmed_size_resumes() {
        let (f, id, expected) = retry_after_offline_failure(0);
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 0);
        assert_eq!(f.observer.final_status(id), Some((Status::Completed, None)));
        assert!(f.observer.first_progress_after_start(id, 1).unwrap() > 0, "continued at the offset");
        assert!(f.server.file("/srv/p.bin").unwrap() == expected);
    }

    #[test]
    fn one_byte_beyond_confirmed_is_foreign() {
        let (f, id, expected) = retry_after_offline_failure(1);
        assert_eq!(f.resolver.calls.load(Ordering::SeqCst), 1, "asked like a first start");
        assert_eq!(f.observer.final_status(id), Some((Status::Skipped, None)));
        assert!(f.server.file("/srv/p.bin").unwrap() == expected, "nothing appended or deleted");
    }
}
