// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Editing remote files in the user's own editor.
//!
//! [`EditSessions::open`] downloads a server file into a folder of its own
//! under the cache root (`cache_root/<id>/<name>`, so the editor still sees
//! the file name) and asks the frontend to open it ([`EditObserver::open_file`]).
//! The frontend watches the folder and calls [`EditSessions::file_changed`]
//! once a save has settled. The core then decides:
//!
//! - same content as the last download or upload: nothing;
//! - an upload is already running: exactly one more round after it;
//! - otherwise ask ([`EditPrompter::ask_upload`]) unless the user chose not
//!   to be asked again for this file, and upload over the session's
//!   [`TransferQueue`].
//!
//! Every upload carries [`Overwrite::IfUnchanged`] with the server file's
//! size and time from the last download or upload. If someone else changed
//! (or removed) the file since, the queue skips the item with
//! [`REMOTE_CHANGED`] and the core asks
//! [`EditPrompter::ask_overwrite_changed`], also when uploads go without
//! asking; only a yes uploads again, with [`Overwrite::Always`].
//!
//! The queue reports to the core through the observer from
//! [`EditSessions::queue_observer`], which wraps the frontend's own. Its
//! callbacks only pass events into a channel: they run under the queue's
//! lock, while the core calls into the queue under its own lock (always in
//! that order, so the two never wait for each other).

use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use tokio::sync::mpsc;

use crate::connection::{runtime, ConnectionHandle};
use crate::transfer::{
    Direction, Overwrite, QueueSummary, Status, TransferId, TransferInfo, TransferObserver, TransferQueue,
    TransferRequest, REMOTE_CHANGED,
};

/// Identifies one edit session within an [`EditSessions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EditId(pub u64);

/// Where an edit session stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditState {
    /// The first download runs.
    Opening,
    /// The local copy matches the server (as far as the core knows).
    Open,
    /// An upload is queued or running (or the core asks about a foreign
    /// change before it).
    Uploading,
    /// The upload was paused in the queue; resuming goes through the queue.
    Paused,
    /// The local copy has changes that are not on the server.
    Dirty,
    /// The last upload failed with this error; the queue offers a retry.
    Failed(String),
    /// Unsent changes of a site that is no longer connected. Attaching a
    /// queue of the same site makes them `Dirty` again.
    Disconnected,
}

/// What the frontend shows of a session.
#[derive(Debug, Clone, PartialEq)]
pub struct EditSessionInfo {
    pub id: EditId,
    pub filename: String,
    pub remote_path: String,
    /// [`ConnectionHandle::host_label`] of the connection it belongs to.
    pub site_key: String,
    pub local_path: PathBuf,
    pub state: EditState,
    /// Saves upload without asking ("do not ask again for this file").
    pub auto_upload: bool,
}

/// The answer to [`EditPrompter::ask_upload`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadAnswer {
    Upload { dont_ask_again: bool },
    /// Also the answer when the dialog is closed.
    Skip,
}

/// Receives everything the sessions do.
///
/// Callbacks may come from any thread, some while the sessions' lock is
/// held (that keeps their order fixed): they must return quickly and must
/// not call back into [`EditSessions`]; forward to the frontend's thread.
pub trait EditObserver: Send + Sync {
    /// A session was added or changed.
    fn session_changed(&self, info: EditSessionInfo);
    /// A session ended. `reason` is set when the first download failed
    /// (the error); `None` otherwise (closed, cancelled, disconnected).
    fn session_removed(&self, id: EditId, reason: Option<String>);
    /// Open `local_path` in the system's editor for its type.
    fn open_file(&self, id: EditId, local_path: PathBuf);
}

/// The two questions of an edit session. A closed dialog answers
/// [`UploadAnswer::Skip`] and `false`.
#[async_trait::async_trait]
pub trait EditPrompter: Send + Sync {
    /// The file was saved with changes: upload it?
    async fn ask_upload(&self, filename: &str) -> UploadAnswer;
    /// Someone else changed (or removed) the file on the server since it
    /// was opened: overwrite it anyway?
    async fn ask_overwrite_changed(&self, filename: &str) -> bool;
}

/// Size and modification time of the server file.
type Stamp = (u64, Option<i64>);

/// A queue item of a session.
struct Item {
    id: TransferId,
    direction: Direction,
    queue: Weak<TransferQueue>,
}

/// Which session a queue item belongs to. Kept for failed and cancelled
/// uploads too, so a retry in the queue is followed.
#[derive(Clone)]
struct Owner {
    edit: EditId,
    direction: Direction,
    queue: Weak<TransferQueue>,
}

struct Session {
    id: EditId,
    filename: String,
    remote_path: String,
    site_key: String,
    dir: PathBuf,
    local_path: PathBuf,
    state: EditState,
    auto_upload: bool,
    /// Where new transfers go.
    queue: Weak<TransferQueue>,
    /// The server file after the last download or upload; `None` when it
    /// could not be read (then an upload asks before it overwrites).
    base_stamp: Option<Stamp>,
    /// The content of the last download or upload.
    base_hash: Option<u64>,
    /// The content when the current upload was queued; the base once it
    /// completed. Taken before the queue reads the file, so a save in
    /// between leads to one upload too many, never one too few.
    pending_hash: Option<u64>,
    /// The download or upload in the queue (queued, running or paused).
    item: Option<Item>,
    /// A save, a question or the end of a transfer is being handled.
    busy: bool,
    /// A save came while busy or uploading: check again afterwards.
    followup: bool,
    /// The site was detached while an upload ran: end the session once it
    /// is done.
    end_after_upload: bool,
    /// "Close" answered with "Upload": end the session once everything is
    /// uploaded. Dropped when the changes stay unsent.
    close_after_upload: bool,
}

impl Session {
    fn info(&self) -> EditSessionInfo {
        EditSessionInfo {
            id: self.id,
            filename: self.filename.clone(),
            remote_path: self.remote_path.clone(),
            site_key: self.site_key.clone(),
            local_path: self.local_path.clone(),
            state: self.state.clone(),
            auto_upload: self.auto_upload,
        }
    }

    /// The state for changes that stay unsent.
    fn unsent_state(&self) -> EditState {
        if self.end_after_upload {
            EditState::Disconnected
        } else {
            EditState::Dirty
        }
    }

    /// The changes stay unsent (`Dirty`, `Failed` or `Disconnected`): a
    /// "close after upload" no longer applies, the session stays.
    fn keep_unsent(&mut self, state: EditState) {
        self.close_after_upload = false;
        self.state = state;
    }

    /// The local copy differs from the last download or upload (read now,
    /// on the calling thread). An unreadable copy holds nothing to lose.
    fn differs_locally(local_path: &Path, base_hash: Option<u64>) -> bool {
        std::fs::read(local_path).is_ok_and(|data| Some(hash_bytes(&data)) != base_hash)
    }

    /// Changes that are not (or not yet) on the server, as far as the
    /// state tells: an unsent state, a save, question or transfer end being
    /// handled, or a save waiting for that.
    fn unsent_by_state(&self) -> bool {
        let state = matches!(
            self.state,
            EditState::Dirty | EditState::Failed(_) | EditState::Disconnected | EditState::Uploading | EditState::Paused
        );
        state || (self.state != EditState::Opening && (self.busy || self.followup))
    }
}

#[derive(Default)]
struct Inner {
    sessions: BTreeMap<u64, Session>,
    owners: HashMap<TransferId, Owner>,
    /// The queue new sessions use, and its site.
    attached: Option<(Weak<TransferQueue>, String)>,
}

/// A queue event for the sessions, in the order the queue sent it.
enum QueueEvent {
    Status(TransferId, Status, Option<String>),
    Removed(TransferId),
}

/// Wraps the frontend's queue observer: forwards everything, and passes the
/// events the sessions need into their channel.
struct QueueEvents {
    inner: Arc<dyn TransferObserver>,
    tx: mpsc::UnboundedSender<QueueEvent>,
}

impl TransferObserver for QueueEvents {
    fn item_added(&self, info: TransferInfo) {
        self.inner.item_added(info);
    }
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
        self.inner.status_changed(id, status, error.clone());
        let _ = self.tx.send(QueueEvent::Status(id, status, error));
    }
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>, bytes_per_second: Option<u64>) {
        self.inner.progress(id, bytes_transferred, total_bytes, bytes_per_second);
    }
    fn queue_drained(&self, summary: QueueSummary) {
        self.inner.queue_drained(summary);
    }
    fn item_removed(&self, id: TransferId) {
        self.inner.item_removed(id);
        let _ = self.tx.send(QueueEvent::Removed(id));
    }
}

/// All edit sessions of a frontend window.
pub struct EditSessions {
    cache_root: PathBuf,
    observer: Arc<dyn EditObserver>,
    prompter: Arc<dyn EditPrompter>,
    next_id: AtomicU64,
    inner: Mutex<Inner>,
    /// Where the sessions' tasks run: the runtime they were created on,
    /// else the core's own.
    rt: tokio::runtime::Handle,
}

/// Content fingerprint.
fn hash_bytes(data: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(data);
    hasher.finish()
}

/// Content fingerprint of a file.
async fn hash_file(path: &Path) -> std::io::Result<u64> {
    Ok(hash_bytes(&tokio::fs::read(path).await?))
}

/// Parent folder and name of a remote path.
fn split_remote(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(0) => ("/", &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => (".", path),
    }
}

/// Size and time of a remote file, from its folder's listing.
async fn remote_stamp(conn: &ConnectionHandle, remote_path: &str) -> Option<Stamp> {
    let (parent, name) = split_remote(remote_path);
    match conn.list_dir(parent).await {
        Ok(entries) => entries.into_iter().find(|e| e.name == name && !e.is_dir).map(|e| (e.size, e.modified)),
        Err(e) => {
            log::warn!("Cannot read the state of {remote_path}: {e}");
            None
        }
    }
}

impl EditSessions {
    pub fn new(cache_root: PathBuf, observer: Arc<dyn EditObserver>, prompter: Arc<dyn EditPrompter>) -> Arc<Self> {
        Arc::new(Self {
            cache_root,
            observer,
            prompter,
            next_id: AtomicU64::new(1),
            inner: Mutex::new(Inner::default()),
            rt: tokio::runtime::Handle::try_current().unwrap_or_else(|_| runtime().handle().clone()),
        })
    }

    /// The observer to give a [`TransferQueue`]: it forwards every event to
    /// `inner` and follows the sessions' own items.
    pub fn queue_observer(self: &Arc<Self>, inner: Arc<dyn TransferObserver>) -> Arc<dyn TransferObserver> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let sessions = Arc::downgrade(self);
        self.rt.spawn(async move {
            while let Some(event) = rx.recv().await {
                let Some(sessions) = sessions.upgrade() else { break };
                match event {
                    QueueEvent::Status(id, status, error) => sessions.on_status(id, status, error),
                    QueueEvent::Removed(id) => sessions.on_removed(id),
                }
            }
        });
        Arc::new(QueueEvents { inner, tx })
    }

    /// New sessions use `queue`. Sessions of `site_key` that were
    /// disconnected with unsent changes become `Dirty`.
    pub fn attach(self: &Arc<Self>, queue: &Arc<TransferQueue>, site_key: String) {
        let mut inner = self.inner.lock().unwrap();
        let weak = Arc::downgrade(queue);
        for session in inner.sessions.values_mut().filter(|s| s.site_key == site_key) {
            session.queue = weak.clone();
            session.end_after_upload = false;
            if session.state == EditState::Disconnected {
                session.state = EditState::Dirty;
                self.observer.session_changed(session.info());
            }
        }
        inner.attached = Some((weak, site_key));
    }

    /// The connection goes away. Sessions without unsent changes end (their
    /// folder is deleted), a running download is cancelled. `Dirty`,
    /// `Failed` and `Paused` sessions become `Disconnected`, and so do `Open`
    /// ones whose local copy changed without a reported save. Sessions with a
    /// queued or running upload end once it is done (or become
    /// `Disconnected` if it does not succeed).
    pub fn detach(self: &Arc<Self>) {
        let mut inner = self.inner.lock().unwrap();
        inner.attached = None;
        let ids: Vec<u64> = inner.sessions.keys().copied().collect();
        for key in ids {
            let Some(session) = inner.sessions.get_mut(&key) else { continue };
            let id = session.id;
            // The first download (running or paused) cannot become an
            // edit any more.
            if session.state == EditState::Opening
                || session.item.as_ref().is_some_and(|item| item.direction == Direction::Download)
            {
                self.cancel_item(session);
                self.end(&mut inner, id, None);
                continue;
            }
            match session.state {
                EditState::Paused => {
                    session.item = None;
                    session.keep_unsent(EditState::Disconnected);
                    self.observer.session_changed(session.info());
                    inner.owners.retain(|_, o| o.edit != id);
                }
                _ if session.busy || session.item.is_some() => session.end_after_upload = true,
                // Saved, but not reported yet: kept like unsent changes.
                EditState::Open if Session::differs_locally(&session.local_path, session.base_hash) => {
                    session.keep_unsent(EditState::Disconnected);
                    self.observer.session_changed(session.info());
                }
                EditState::Open => self.end(&mut inner, id, None),
                EditState::Disconnected | EditState::Opening => {}
                EditState::Dirty | EditState::Failed(_) | EditState::Uploading => {
                    session.keep_unsent(EditState::Disconnected);
                    self.observer.session_changed(session.info());
                    inner.owners.retain(|_, o| o.edit != id);
                }
            }
        }
    }

    /// Start editing `remote_path` of the attached site. The same file again
    /// reuses its session and opens the editor again. `None` without an
    /// attached queue (or when the cache folder cannot be created).
    pub fn open(self: &Arc<Self>, remote_path: &str) -> Option<EditId> {
        let mut inner = self.inner.lock().unwrap();
        let (weak, site_key) = inner.attached.clone()?;
        let queue = weak.upgrade()?;
        if let Some(session) = inner.sessions.values().find(|s| s.site_key == site_key && s.remote_path == remote_path) {
            // Never a second download; the editor again in every state but
            // the first download (whose partial file is no edit).
            let reopen = match session.state {
                EditState::Opening => false,
                EditState::Disconnected => session.local_path.exists(),
                _ => true,
            };
            if reopen {
                self.observer.open_file(session.id, session.local_path.clone());
            }
            return Some(session.id);
        }
        let filename = split_remote(remote_path).1.to_string();
        if filename.is_empty() {
            return None;
        }
        let id = EditId(self.next_id.fetch_add(1, Ordering::SeqCst));
        let dir = self.cache_root.join(id.0.to_string());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            log::warn!("Cannot create {}: {e}", dir.display());
            return None;
        }
        let local_path = dir.join(&filename);
        let request = TransferRequest {
            filename: filename.clone(),
            local_path: local_path.clone(),
            remote_path: remote_path.to_string(),
            direction: Direction::Download,
            overwrite: Some(Overwrite::Always),
        };
        // Under the lock: the item's events wait until it is recorded.
        let item = queue.enqueue_front(vec![request])[0];
        inner.owners.insert(item, Owner { edit: id, direction: Direction::Download, queue: weak.clone() });
        let session = Session {
            id,
            filename,
            remote_path: remote_path.to_string(),
            site_key,
            dir,
            local_path,
            state: EditState::Opening,
            auto_upload: false,
            queue: weak.clone(),
            base_stamp: None,
            base_hash: None,
            pending_hash: None,
            item: Some(Item { id: item, direction: Direction::Download, queue: weak }),
            busy: false,
            followup: false,
            end_after_upload: false,
            close_after_upload: false,
        };
        self.observer.session_changed(session.info());
        inner.sessions.insert(id.0, session);
        Some(id)
    }

    /// The local copy may have changed (the editor saved): upload it if its
    /// content changed, asking first unless `auto_upload` is set.
    pub fn file_changed(self: &Arc<Self>, id: EditId) {
        self.save(id, true);
    }

    /// Like [`file_changed`](Self::file_changed) without the upload
    /// question (the foreign-change check still applies). A `Paused`
    /// upload is resumed in its queue (a save during the pause was noted
    /// and is checked after it). Does nothing for a `Disconnected` session.
    pub fn upload_now(self: &Arc<Self>, id: EditId) {
        self.save(id, false);
    }

    /// "Close" answered with "Upload": upload like
    /// [`upload_now`](Self::upload_now), then end the session once it is
    /// `Open` with nothing left to do (a save during the upload is uploaded
    /// first, without the upload question). If the upload fails, is
    /// cancelled or a foreign change is not overwritten, the session stays
    /// with its changes unsent (and no longer closes by itself). Does
    /// nothing for an `Opening` or `Disconnected` session.
    pub fn close_after_upload(self: &Arc<Self>, id: EditId) {
        {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(&id.0) else { return };
            if matches!(session.state, EditState::Opening | EditState::Disconnected) {
                return;
            }
            session.close_after_upload = true;
        }
        self.save(id, false);
    }

    /// End a session without asking: its queued or running transfer is
    /// cancelled and its folder deleted.
    pub fn close(self: &Arc<Self>, id: EditId) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(session) = inner.sessions.get_mut(&id.0) {
            self.cancel_item(session);
            self.end(&mut inner, id, None);
        }
    }

    /// Whether the sessions still need `queue` (and its connection): a
    /// session's upload waits, runs or is paused in it, or a save, a question
    /// or the end of a transfer of a session using it is being handled. A
    /// session that ended up unsent (`Disconnected`) holds nothing. A
    /// frontend keeps a detached queue alive until this is false and the
    /// queue is idle.
    pub fn holds_queue(&self, queue: &Arc<TransferQueue>) -> bool {
        let ptr = Arc::as_ptr(queue);
        self.inner.lock().unwrap().sessions.values().any(|s| {
            let in_queue = s.item.as_ref().is_some_and(|item| item.queue.as_ptr() == ptr);
            let uses = s.queue.as_ptr() == ptr;
            in_queue || (uses && s.busy)
        })
    }

    pub fn sessions(&self) -> Vec<EditSessionInfo> {
        self.inner.lock().unwrap().sessions.values().map(Session::info).collect()
    }

    /// Sessions whose changes are not (or not yet) on the server: an
    /// unsent state, a save or question being handled, and also an `Open`
    /// session whose local copy differs from the last download or upload
    /// although no save was reported yet (the frontend's quiet second, or
    /// no folder monitor). That last check reads the files, on the calling
    /// thread.
    pub fn unsent(&self) -> Vec<EditSessionInfo> {
        let candidates: Vec<(EditSessionInfo, Option<Option<u64>>)> = {
            let inner = self.inner.lock().unwrap();
            inner
                .sessions
                .values()
                .filter_map(|s| {
                    if s.unsent_by_state() {
                        Some((s.info(), None))
                    } else if s.state == EditState::Open {
                        Some((s.info(), Some(s.base_hash)))
                    } else {
                        None
                    }
                })
                .collect()
        };
        candidates
            .into_iter()
            .filter(|(info, base)| match base {
                None => true,
                Some(base) => Session::differs_locally(&info.local_path, *base),
            })
            .map(|(info, _)| info)
            .collect()
    }

    /// End every session (cancelling their transfers) and delete the
    /// cache root, for quitting.
    pub fn discard_all(&self) {
        let mut inner = self.inner.lock().unwrap();
        let ids: Vec<u64> = inner.sessions.keys().copied().collect();
        for key in ids {
            if let Some(session) = inner.sessions.get_mut(&key) {
                let id = session.id;
                self.cancel_item(session);
                self.end(&mut inner, id, None);
            }
        }
        if let Err(e) = std::fs::remove_dir_all(&self.cache_root) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Cannot delete {}: {e}", self.cache_root.display());
            }
        }
    }

    /// Nothing runs, waits in the queue or waits for an answer.
    #[cfg(test)]
    fn settled(&self) -> bool {
        self.inner.lock().unwrap().sessions.values().all(|s| {
            !s.busy && !s.followup && (s.item.is_none() || s.state == EditState::Paused) && s.state != EditState::Opening
        })
    }

    /// Cancel the session's queue item, if any.
    fn cancel_item(&self, session: &mut Session) {
        if let Some(item) = session.item.take() {
            if let Some(queue) = item.queue.upgrade() {
                queue.cancel(item.id);
            }
        }
    }

    /// Remove a session and its folder (with the lock held).
    fn end(&self, inner: &mut Inner, id: EditId, reason: Option<String>) {
        let Some(session) = inner.sessions.remove(&id.0) else { return };
        inner.owners.retain(|_, o| o.edit != id);
        if let Err(e) = std::fs::remove_dir_all(&session.dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Cannot delete {}: {e}", session.dir.display());
            }
        }
        self.observer.session_removed(id, reason);
    }

    fn save(self: &Arc<Self>, id: EditId, ask: bool) {
        let mut inner = self.inner.lock().unwrap();
        let Some(session) = inner.sessions.get_mut(&id.0) else { return };
        if matches!(session.state, EditState::Opening | EditState::Disconnected) {
            return;
        }
        if !ask && session.state == EditState::Paused {
            // "Upload" for a paused upload: go on with it. Its state is set
            // here, so a detach right after sees an upload, not a pause.
            if let Some(item) = session.item.as_ref().filter(|item| item.direction == Direction::Upload) {
                if item.queue.upgrade().is_some_and(|queue| queue.resume(item.id)) {
                    session.state = EditState::Uploading;
                    self.observer.session_changed(session.info());
                    return;
                }
            }
        }
        if session.busy || session.item.is_some() {
            session.followup = true;
            return;
        }
        session.busy = true;
        let sessions = self.clone();
        self.rt.spawn(async move { sessions.run_save(id, ask).await });
    }

    /// Compare the local copy with the base, ask, upload.
    async fn run_save(self: Arc<Self>, id: EditId, ask: bool) {
        loop {
            if self.save_round(id, ask).await {
                return;
            }
        }
    }

    /// One round of `run_save`; `false` when a save during it asks for
    /// another round.
    async fn save_round(self: &Arc<Self>, id: EditId, ask: bool) -> bool {
        let (path, filename) = {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(&id.0) else { return true };
            // This round covers every save so far.
            session.followup = false;
            (session.local_path.clone(), session.filename.clone())
        };
        let hash = hash_file(&path).await;
        let auto_upload = {
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(&id.0) else { return true };
            let hash = match hash {
                Ok(hash) => hash,
                Err(e) => {
                    // Never "unchanged": what the editor saved is unknown.
                    log::warn!("Cannot read {}: {e}", path.display());
                    let state = if session.end_after_upload {
                        EditState::Disconnected
                    } else {
                        EditState::Failed(e.to_string())
                    };
                    session.keep_unsent(state);
                    self.observer.session_changed(session.info());
                    // Saved again meanwhile: another round, still busy.
                    if session.followup {
                        return false;
                    }
                    session.busy = false;
                    return true;
                }
            };
            if session.base_hash == Some(hash) {
                if session.end_after_upload {
                    self.end(&mut inner, id, None);
                    return true;
                }
                if matches!(session.state, EditState::Dirty | EditState::Failed(_)) {
                    session.state = EditState::Open;
                    self.observer.session_changed(session.info());
                }
                // Saved again meanwhile: another round, still busy.
                if session.followup {
                    return false;
                }
                session.busy = false;
                if session.close_after_upload {
                    self.end(&mut inner, id, None);
                }
                return true;
            }
            session.auto_upload
        };
        if ask && !auto_upload {
            let answer = self.prompter.ask_upload(&filename).await;
            let mut inner = self.inner.lock().unwrap();
            let Some(session) = inner.sessions.get_mut(&id.0) else { return true };
            match answer {
                UploadAnswer::Skip => {
                    // The answer covers saves while the question was open.
                    session.busy = false;
                    session.followup = false;
                    let state = session.unsent_state();
                    session.keep_unsent(state);
                    self.observer.session_changed(session.info());
                    return true;
                }
                UploadAnswer::Upload { dont_ask_again } => {
                    if dont_ask_again && !session.auto_upload {
                        session.auto_upload = true;
                        self.observer.session_changed(session.info());
                    }
                }
            }
        }
        self.start_upload(id, false).await;
        true
    }

    /// Queue an upload of the local copy. Without `always` it replaces the
    /// server file only while it is unchanged; with an unknown base it asks
    /// first.
    async fn start_upload(self: &Arc<Self>, id: EditId, mut always: bool) {
        loop {
            let path = {
                let mut inner = self.inner.lock().unwrap();
                let Some(session) = inner.sessions.get_mut(&id.0) else { return };
                session.followup = false;
                session.local_path.clone()
            };
            let hash = hash_file(&path).await;
            let filename = {
                let mut guard = self.inner.lock().unwrap();
                let inner = &mut *guard;
                let Some(session) = inner.sessions.get_mut(&id.0) else { return };
                let hash = match hash {
                    Ok(hash) => hash,
                    Err(e) => {
                        session.busy = false;
                        session.keep_unsent(EditState::Failed(e.to_string()));
                        self.observer.session_changed(session.info());
                        return;
                    }
                };
                let Some(queue) = session.queue.upgrade() else {
                    session.busy = false;
                    session.keep_unsent(EditState::Disconnected);
                    self.observer.session_changed(session.info());
                    return;
                };
                let overwrite = match (always, session.base_stamp) {
                    (true, _) => Some(Overwrite::Always),
                    (false, Some((size, modified))) => Some(Overwrite::IfUnchanged { size, modified }),
                    (false, None) => None,
                };
                match overwrite {
                    Some(overwrite) => {
                        session.pending_hash = Some(hash);
                        session.busy = false;
                        session.state = EditState::Uploading;
                        let request = TransferRequest {
                            filename: session.filename.clone(),
                            local_path: session.local_path.clone(),
                            remote_path: session.remote_path.clone(),
                            direction: Direction::Upload,
                            overwrite: Some(overwrite),
                        };
                        // Under the lock: the item's events wait until it
                        // is recorded.
                        let item = queue.enqueue_front(vec![request])[0];
                        let weak = Arc::downgrade(&queue);
                        inner.owners.insert(item, Owner { edit: id, direction: Direction::Upload, queue: weak.clone() });
                        session.item = Some(Item { id: item, direction: Direction::Upload, queue: weak });
                        self.observer.session_changed(session.info());
                        return;
                    }
                    None => session.filename.clone(),
                }
            };
            // What the server holds is unknown: never overwrite it silently.
            if !self.ask_overwrite(id, &filename).await {
                return;
            }
            always = true;
        }
    }

    /// Ask whether to overwrite a foreign change; on no the changes stay
    /// unsent. Returns the answer.
    async fn ask_overwrite(self: &Arc<Self>, id: EditId, filename: &str) -> bool {
        if self.prompter.ask_overwrite_changed(filename).await {
            return true;
        }
        let mut inner = self.inner.lock().unwrap();
        if let Some(session) = inner.sessions.get_mut(&id.0) {
            session.busy = false;
            session.followup = false;
            let state = session.unsent_state();
            session.keep_unsent(state);
            self.observer.session_changed(session.info());
        }
        false
    }

    /// A status of a queue item; acts only on the sessions' own.
    fn on_status(self: &Arc<Self>, tid: TransferId, status: Status, error: Option<String>) {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        let Some(owner) = inner.owners.get(&tid).cloned() else { return };
        let id = owner.edit;
        let Some(session) = inner.sessions.get_mut(&id.0) else {
            inner.owners.remove(&tid);
            return;
        };
        let current = session.item.as_ref().is_some_and(|item| item.id == tid);
        match status {
            Status::Queued | Status::Active => {
                if current {
                    if session.state == EditState::Paused {
                        session.state = EditState::Uploading;
                        self.observer.session_changed(session.info());
                    }
                } else if owner.direction == Direction::Upload
                    && session.item.is_none()
                    && !session.busy
                    && session.state != EditState::Disconnected
                {
                    // An upload retried in the queue.
                    session.item = Some(Item { id: tid, direction: Direction::Upload, queue: owner.queue });
                    session.state = EditState::Uploading;
                    self.observer.session_changed(session.info());
                }
                return;
            }
            _ if !current => return,
            Status::Paused => {
                // A paused first download stays `Opening`: the partial
                // file must never count as an edit.
                if owner.direction == Direction::Upload {
                    session.state = EditState::Paused;
                    self.observer.session_changed(session.info());
                }
                return;
            }
            _ => {}
        }
        let Some(item) = session.item.take() else { return };
        match (item.direction, status) {
            (Direction::Download, Status::Completed) => {
                inner.owners.remove(&tid);
                session.busy = true;
                let sessions = self.clone();
                self.rt.spawn(async move { sessions.download_done(id, item.queue).await });
            }
            (Direction::Download, _) => {
                let reason = match status {
                    Status::Cancelled => None,
                    _ => Some(error.unwrap_or_else(|| "download skipped".into())),
                };
                self.end(inner, id, reason);
            }
            (Direction::Upload, Status::Completed) => {
                inner.owners.remove(&tid);
                session.busy = true;
                let sessions = self.clone();
                self.rt.spawn(async move { sessions.upload_done(id, item.queue).await });
            }
            (Direction::Upload, Status::Skipped) if error.as_deref() == Some(REMOTE_CHANGED) => {
                inner.owners.remove(&tid);
                session.busy = true;
                let filename = session.filename.clone();
                let sessions = self.clone();
                self.rt.spawn(async move {
                    if sessions.ask_overwrite(id, &filename).await {
                        sessions.start_upload(id, true).await;
                    }
                });
            }
            (Direction::Upload, Status::Failed) => {
                session.followup = false;
                let state = if session.end_after_upload {
                    EditState::Disconnected
                } else {
                    EditState::Failed(error.unwrap_or_default())
                };
                session.keep_unsent(state);
                self.observer.session_changed(session.info());
            }
            (Direction::Upload, _) => {
                // Cancelled (or skipped for another reason): the changes
                // are still local and can be sent again.
                session.followup = false;
                let state = session.unsent_state();
                session.keep_unsent(state);
                self.observer.session_changed(session.info());
            }
        }
    }

    /// A queue item left the queue. Finished items do not matter (clearing
    /// them leaves the sessions alone); a removed paused upload leaves its
    /// changes unsent, a removed paused first download ends the session.
    fn on_removed(&self, tid: TransferId) {
        let mut guard = self.inner.lock().unwrap();
        let inner = &mut *guard;
        let Some(owner) = inner.owners.remove(&tid) else { return };
        let Some(session) = inner.sessions.get_mut(&owner.edit.0) else { return };
        if session.item.as_ref().is_some_and(|item| item.id == tid) {
            session.item = None;
            if owner.direction == Direction::Download {
                // The first download will not finish: nothing to edit.
                self.end(inner, owner.edit, None);
                return;
            }
            let state = session.unsent_state();
            session.keep_unsent(state);
            self.observer.session_changed(session.info());
        }
    }

    /// The first download is done: remember the server state and the
    /// content, open the editor.
    async fn download_done(self: Arc<Self>, id: EditId, queue: Weak<TransferQueue>) {
        let Some((remote_path, local_path)) = self.paths(id) else { return };
        let stamp = match queue.upgrade() {
            Some(queue) => remote_stamp(queue.connection(), &remote_path).await,
            None => None,
        };
        let hash = hash_file(&local_path).await.ok();
        let mut inner = self.inner.lock().unwrap();
        let Some(session) = inner.sessions.get_mut(&id.0) else { return };
        session.base_stamp = stamp;
        session.base_hash = hash;
        session.busy = false;
        session.state = EditState::Open;
        self.observer.session_changed(session.info());
        self.observer.open_file(id, session.local_path.clone());
    }

    /// An upload is done: the server state and the uploaded content are the
    /// new base. A save during the upload starts one more round.
    async fn upload_done(self: Arc<Self>, id: EditId, queue: Weak<TransferQueue>) {
        let Some((remote_path, _)) = self.paths(id) else { return };
        let stamp = match queue.upgrade() {
            Some(queue) => remote_stamp(queue.connection(), &remote_path).await,
            None => None,
        };
        let mut inner = self.inner.lock().unwrap();
        let Some(session) = inner.sessions.get_mut(&id.0) else { return };
        session.base_stamp = stamp;
        session.base_hash = session.pending_hash;
        session.busy = false;
        let mut again = std::mem::take(&mut session.followup);
        if again && session.end_after_upload {
            // A save reported during the upload may hold nothing new (the
            // late report of the uploaded one).
            again = Session::differs_locally(&session.local_path, session.base_hash);
        }
        if session.end_after_upload {
            if again {
                // Saved again during the upload: those changes stay.
                session.keep_unsent(EditState::Disconnected);
                self.observer.session_changed(session.info());
            } else {
                self.end(&mut inner, id, None);
            }
            return;
        }
        session.state = EditState::Open;
        self.observer.session_changed(session.info());
        if again {
            // Stays busy, so the sessions never look idle in between.
            // Closing with "Upload" covers the saves during the upload: no
            // question for them.
            session.busy = true;
            let ask = !session.close_after_upload;
            let sessions = self.clone();
            self.rt.spawn(async move { sessions.run_save(id, ask).await });
        } else if session.close_after_upload {
            self.end(&mut inner, id, None);
        }
    }

    fn paths(&self, id: EditId) -> Option<(String, PathBuf)> {
        let inner = self.inner.lock().unwrap();
        inner.sessions.get(&id.0).map(|s| (s.remote_path.clone(), s.local_path.clone()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::connection::{ConnectionHandle, ProtocolFactory};
    use crate::testing::MemoryProtocol;
    use crate::transfer::{
        ConflictResolution, ConflictResolver, Direction, QueueSummary, Status, TransferId, TransferInfo,
        TransferObserver, TransferQueue,
    };

    const SITE: &str = "t";

    #[derive(Debug, Clone, PartialEq)]
    enum EditEvent {
        Changed(EditSessionInfo),
        Removed(EditId, Option<String>),
        Open(EditId, PathBuf),
    }

    #[derive(Default)]
    struct RecordingEdits {
        events: Mutex<Vec<EditEvent>>,
    }

    impl EditObserver for RecordingEdits {
        fn session_changed(&self, info: EditSessionInfo) {
            self.events.lock().unwrap().push(EditEvent::Changed(info));
        }
        fn session_removed(&self, id: EditId, reason: Option<String>) {
            self.events.lock().unwrap().push(EditEvent::Removed(id, reason));
        }
        fn open_file(&self, id: EditId, local_path: PathBuf) {
            self.events.lock().unwrap().push(EditEvent::Open(id, local_path));
        }
    }

    impl RecordingEdits {
        fn opened(&self, id: EditId) -> Vec<PathBuf> {
            self.events.lock().unwrap().iter().filter_map(|e| match e {
                EditEvent::Open(i, path) if *i == id => Some(path.clone()),
                _ => None,
            }).collect()
        }
        fn removed(&self, id: EditId) -> Option<Option<String>> {
            self.events.lock().unwrap().iter().find_map(|e| match e {
                EditEvent::Removed(i, reason) if *i == id => Some(reason.clone()),
                _ => None,
            })
        }
    }

    #[derive(Default)]
    struct ScriptedPrompter {
        uploads: Mutex<VecDeque<UploadAnswer>>,
        overwrites: Mutex<VecDeque<bool>>,
        upload_calls: AtomicUsize,
        overwrite_calls: AtomicUsize,
        /// While set, `ask_overwrite_changed` waits (a dialog left open).
        hold_overwrite: std::sync::atomic::AtomicBool,
        /// While set, `ask_upload` waits (a dialog left open).
        hold_upload: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl EditPrompter for ScriptedPrompter {
        async fn ask_upload(&self, _filename: &str) -> UploadAnswer {
            self.upload_calls.fetch_add(1, Ordering::SeqCst);
            while self.hold_upload.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            self.uploads.lock().unwrap().pop_front().unwrap_or(UploadAnswer::Skip)
        }
        async fn ask_overwrite_changed(&self, _filename: &str) -> bool {
            self.overwrite_calls.fetch_add(1, Ordering::SeqCst);
            while self.hold_overwrite.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            self.overwrites.lock().unwrap().pop_front().unwrap_or(false)
        }
    }

    impl ScriptedPrompter {
        fn answer_upload(&self, answer: UploadAnswer) {
            self.uploads.lock().unwrap().push_back(answer);
        }
        fn answer_overwrite(&self, answer: bool) {
            self.overwrites.lock().unwrap().push_back(answer);
        }
        fn upload_calls(&self) -> usize {
            self.upload_calls.load(Ordering::SeqCst)
        }
        fn overwrite_calls(&self) -> usize {
            self.overwrite_calls.load(Ordering::SeqCst)
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum QueueEvent {
        Added(TransferId, Direction),
        Status(TransferId, Status),
        Progress(TransferId, u64),
        Drained,
        Removed(TransferId),
    }

    #[derive(Default)]
    struct RecordingQueue {
        events: Mutex<Vec<QueueEvent>>,
    }

    impl TransferObserver for RecordingQueue {
        fn item_added(&self, info: TransferInfo) {
            self.events.lock().unwrap().push(QueueEvent::Added(info.id, info.request.direction));
        }
        fn status_changed(&self, id: TransferId, status: Status, _error: Option<String>) {
            self.events.lock().unwrap().push(QueueEvent::Status(id, status));
        }
        fn progress(&self, id: TransferId, bytes: u64, _total: Option<u64>, _rate: Option<u64>) {
            self.events.lock().unwrap().push(QueueEvent::Progress(id, bytes));
        }
        fn queue_drained(&self, _summary: QueueSummary) {
            self.events.lock().unwrap().push(QueueEvent::Drained);
        }
        fn item_removed(&self, id: TransferId) {
            self.events.lock().unwrap().push(QueueEvent::Removed(id));
        }
    }

    impl RecordingQueue {
        fn added(&self, direction: Direction) -> Vec<TransferId> {
            self.events.lock().unwrap().iter().filter_map(|e| match e {
                QueueEvent::Added(id, d) if *d == direction => Some(*id),
                _ => None,
            }).collect()
        }
        fn has(&self, event: &QueueEvent) -> bool {
            self.events.lock().unwrap().contains(event)
        }
        fn progressed(&self, id: TransferId) -> bool {
            self.events.lock().unwrap().iter().any(|e| matches!(e, QueueEvent::Progress(i, b) if *i == id && *b > 0))
        }
    }

    /// Edit items never ask about an existing destination.
    struct NoResolver;

    #[async_trait::async_trait]
    impl ConflictResolver for NoResolver {
        async fn resolve(&self, filename: &str, _source: u64, _dest: Option<u64>) -> Option<ConflictResolution> {
            panic!("conflict question for {filename}");
        }
    }

    struct Fixture {
        edits: Arc<EditSessions>,
        queue: Arc<TransferQueue>,
        server: MemoryProtocol,
        observer: Arc<RecordingEdits>,
        prompter: Arc<ScriptedPrompter>,
        transfers: Arc<RecordingQueue>,
        cache_root: PathBuf,
    }

    fn server() -> MemoryProtocol {
        MemoryProtocol::new().with_dir("/srv").with_file("/srv/index.php", b"<?php 1", 1_000)
    }

    fn fixture(server: MemoryProtocol) -> Fixture {
        let cache_root = std::env::temp_dir().join(format!("cargo-edit-{}", uuid::Uuid::new_v4()));
        let observer = Arc::new(RecordingEdits::default());
        let prompter = Arc::new(ScriptedPrompter::default());
        let transfers = Arc::new(RecordingQueue::default());
        let edits = EditSessions::new(cache_root.clone(), observer.clone(), prompter.clone());
        let sibling = server.clone();
        let factory: ProtocolFactory = Arc::new(move || Box::new(sibling.handle()));
        let browse = server.connected_handle().expect("browse connection");
        let conn = Arc::new(ConnectionHandle::from_protocol_with_factory(Box::new(browse), SITE.into(), "/".into(), factory));
        let queue = TransferQueue::new(conn, edits.queue_observer(transfers.clone()), Arc::new(NoResolver));
        edits.attach(&queue, SITE.into());
        Fixture { edits, queue, server, observer, prompter, transfers, cache_root }
    }

    fn wait_until(what: &str, check: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    impl Fixture {
        fn info(&self, id: EditId) -> Option<EditSessionInfo> {
            self.edits.sessions().into_iter().find(|s| s.id == id)
        }
        fn state(&self, id: EditId) -> Option<EditState> {
            self.info(id).map(|i| i.state)
        }
        /// Wait until nothing runs or waits for an answer, then return the
        /// state of `id`.
        fn settle(&self, id: EditId) -> Option<EditState> {
            wait_until("edit sessions to settle", || self.edits.settled());
            self.state(id)
        }
        /// Open `remote_path` and wait until the download is done.
        fn open(&self, remote_path: &str) -> EditId {
            let id = self.edits.open(remote_path).expect("session");
            assert_eq!(self.settle(id), Some(EditState::Open));
            id
        }
        fn local(&self, id: EditId) -> PathBuf {
            self.info(id).unwrap().local_path
        }
        /// Save new content in the "editor" and tell the sessions.
        fn save(&self, id: EditId, data: &[u8]) {
            std::fs::write(self.local(id), data).unwrap();
            self.edits.file_changed(id);
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.cache_root);
        }
    }

    #[test]
    fn open_downloads_and_opens_file() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        let expected = f.cache_root.join(id.0.to_string()).join("index.php");
        assert_eq!(f.observer.opened(id), vec![expected.clone()]);
        assert_eq!(std::fs::read(&expected).unwrap(), b"<?php 1");
        let info = f.info(id).unwrap();
        assert_eq!(info.local_path, expected);
        assert_eq!(info.filename, "index.php");
        assert_eq!(info.remote_path, "/srv/index.php");
        assert_eq!(info.site_key, SITE);
        assert!(!info.auto_upload);
    }

    #[test]
    fn open_without_queue_gives_none() {
        let f = fixture(server());
        f.edits.detach();
        assert_eq!(f.edits.open("/srv/index.php"), None);
        assert!(f.edits.sessions().is_empty());
    }

    #[test]
    fn cache_path_keeps_file_name() {
        let f = fixture(server().with_file("/srv/Über uns.html", b"<p>", 1_000));
        let id = f.open("/srv/Über uns.html");
        let path = f.local(id);
        assert_eq!(path.file_name().unwrap(), "Über uns.html");
        assert_eq!(std::fs::read(&path).unwrap(), b"<p>");
    }

    #[test]
    fn open_same_file_reuses_session() {
        let f = fixture(server());
        let first = f.open("/srv/index.php");
        let second = f.edits.open("/srv/index.php").unwrap();
        assert_eq!(first, second);
        assert_eq!(f.transfers.added(Direction::Download).len(), 1);
        assert_eq!(f.observer.opened(first).len(), 2);
        assert_eq!(f.edits.sessions().len(), 1);
    }

    #[test]
    fn failed_download_ends_session() {
        let f = fixture(server());
        let id = f.edits.open("/srv/missing.php").unwrap();
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert!(f.observer.removed(id).unwrap().is_some(), "a reason for the toast");
        assert!(f.edits.sessions().is_empty());
        assert!(!f.cache_root.join(id.0.to_string()).exists());
    }

    /// Open `/srv/index.php` on a slow server with a large file and pause
    /// the download once it wrote something.
    fn paused_first_download(f: &Fixture) -> (EditId, TransferId) {
        f.server.set_file("/srv/index.php", &vec![b'x'; 64 * 1024], 1_000);
        f.server.set_chunk_delay(Duration::from_millis(20));
        let id = f.edits.open("/srv/index.php").unwrap();
        let download = f.transfers.added(Direction::Download)[0];
        wait_until("download to start", || f.transfers.progressed(download));
        assert!(f.queue.pause(download));
        wait_until("download paused", || f.transfers.has(&QueueEvent::Status(download, Status::Paused)));
        (id, download)
    }

    #[test]
    fn paused_first_download_stays_opening() {
        let f = fixture(server());
        let (id, download) = paused_first_download(&f);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(f.state(id), Some(EditState::Opening));
        assert!(f.edits.unsent().is_empty());
        assert!(f.observer.opened(id).is_empty());

        // Resuming it from the queue opens the file as usual.
        f.server.set_chunk_delay(Duration::from_millis(1));
        assert!(f.queue.resume(download));
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.observer.opened(id).len(), 1);
        assert_eq!(std::fs::read(f.local(id)).unwrap(), vec![b'x'; 64 * 1024]);
    }

    #[test]
    fn detach_with_paused_first_download_ends_session() {
        let f = fixture(server());
        let (id, download) = paused_first_download(&f);
        f.edits.detach();
        assert_eq!(f.state(id), None);
        assert_eq!(f.observer.removed(id), Some(None));
        assert!(!f.cache_root.join(id.0.to_string()).exists());
        wait_until("download cancelled", || f.transfers.has(&QueueEvent::Status(download, Status::Cancelled)));
        f.edits.attach(&f.queue, SITE.into());
        assert!(f.edits.sessions().is_empty());
        assert!(f.transfers.added(Direction::Upload).is_empty());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), vec![b'x'; 64 * 1024]);
    }

    #[test]
    fn removed_paused_first_download_ends_session() {
        let f = fixture(server());
        let (id, _download) = paused_first_download(&f);
        // What a disconnect does with paused items.
        assert_eq!(f.queue.discard_inactive().len(), 1);
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.observer.removed(id), Some(None));
        assert!(f.edits.sessions().is_empty());
        assert!(!f.cache_root.join(id.0.to_string()).exists());
        assert!(f.transfers.added(Direction::Upload).is_empty());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), vec![b'x'; 64 * 1024]);
    }

    #[test]
    fn save_while_opening_does_nothing() {
        let f = fixture(server());
        let (id, _download) = paused_first_download(&f);
        std::fs::write(f.local(id), b"partial edit").unwrap();
        f.edits.file_changed(id);
        f.edits.upload_now(id);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(f.state(id), Some(EditState::Opening));
        assert_eq!(f.prompter.upload_calls(), 0);
        assert_eq!(f.prompter.overwrite_calls(), 0);
        assert!(f.transfers.added(Direction::Upload).is_empty());
    }

    #[test]
    fn unchanged_save_does_nothing() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        // The editor writes the same bytes again.
        f.save(id, b"<?php 1");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.prompter.upload_calls(), 0);
        assert!(f.transfers.added(Direction::Upload).is_empty());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 1");
    }

    #[test]
    fn changed_save_asks_then_uploads() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        assert_eq!(f.prompter.upload_calls(), 1);

        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, b"<?php 3");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.prompter.upload_calls(), 2);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 3");
        assert_eq!(f.prompter.overwrite_calls(), 0);
        assert!(!f.info(id).unwrap().auto_upload);
    }

    #[test]
    fn dont_ask_again_uploads_silently() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: true });
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert!(f.info(id).unwrap().auto_upload);

        f.save(id, b"<?php 3");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.prompter.upload_calls(), 1);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 3");
    }

    #[test]
    fn skip_marks_dirty_and_upload_now_sends() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Dirty));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 1");
        assert_eq!(f.edits.unsent().len(), 1);

        f.edits.upload_now(id);
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        assert_eq!(f.prompter.upload_calls(), 1);
        assert!(f.edits.unsent().is_empty());
    }

    #[test]
    fn foreign_change_asks_even_with_auto_upload() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: true });
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Open));

        // Someone else writes the file on the server.
        f.server.set_file("/srv/index.php", b"<?php foreign", 5_000);
        f.prompter.answer_overwrite(false);
        f.save(id, b"<?php 3");
        assert_eq!(f.settle(id), Some(EditState::Dirty));
        assert_eq!(f.prompter.overwrite_calls(), 1);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php foreign");

        f.prompter.answer_overwrite(true);
        f.save(id, b"<?php 4");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.prompter.overwrite_calls(), 2);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 4");
        assert_eq!(f.prompter.upload_calls(), 1);

        // The overwrite set a new base: the next save goes through silently.
        f.save(id, b"<?php 5");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.prompter.overwrite_calls(), 2);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 5");
    }

    #[test]
    fn upload_asks_when_remote_file_vanished() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.remove_file("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Dirty));
        assert_eq!(f.prompter.overwrite_calls(), 1);
        assert_eq!(f.server.file("/srv/index.php"), None);
    }

    #[test]
    fn save_during_upload_queues_one_more() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: true });
        f.save(id, &vec![b'a'; 64 * 1024]);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        f.save(id, b"<?php b");
        f.save(id, b"<?php c");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.transfers.added(Direction::Upload).len(), 2);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php c");
        assert_eq!(f.prompter.upload_calls(), 1);
    }

    #[test]
    fn cancelled_upload_marks_dirty() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, &vec![b'a'; 64 * 1024]);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        assert_eq!(f.state(id), Some(EditState::Uploading));
        let upload = f.transfers.added(Direction::Upload)[0];
        assert!(f.queue.cancel(upload));
        wait_until("cancelled", || f.state(id) == Some(EditState::Dirty));
        assert_eq!(f.settle(id), Some(EditState::Dirty));
    }

    #[test]
    fn paused_upload_shows_paused_and_resume_finishes_it() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        let data = vec![b'p'; 64 * 1024];
        f.save(id, &data);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        let upload = f.transfers.added(Direction::Upload)[0];
        assert!(f.queue.pause(upload));
        wait_until("paused", || f.state(id) == Some(EditState::Paused));
        assert_eq!(f.edits.unsent().len(), 1);
        assert!(f.queue.resume(upload));
        wait_until("uploading again", || f.state(id) != Some(EditState::Paused));
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), data);
    }

    #[test]
    fn failed_upload_keeps_session_with_error() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.fail_next_transfer();
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, b"<?php 2");
        assert!(matches!(f.settle(id), Some(EditState::Failed(_))));
        assert_eq!(f.edits.unsent().len(), 1);

        // "Retry" in the queue finishes it and sets a new base.
        let upload = f.transfers.added(Direction::Upload)[0];
        assert!(f.queue.retry(upload));
        wait_until("retried upload done", || f.state(id) == Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.transfers.added(Direction::Upload).len(), 1);
    }

    #[test]
    fn detach_keeps_dirty_sessions() {
        let f = fixture(server().with_file("/srv/b.txt", b"b", 1_000));
        let clean = f.open("/srv/index.php");
        let dirty = f.open("/srv/b.txt");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(dirty, b"b2");
        assert_eq!(f.settle(dirty), Some(EditState::Dirty));
        let clean_dir = f.cache_root.join(clean.0.to_string());
        assert!(clean_dir.exists());

        f.edits.detach();
        assert_eq!(f.state(clean), None);
        assert_eq!(f.observer.removed(clean), Some(None));
        assert!(!clean_dir.exists());
        assert_eq!(f.state(dirty), Some(EditState::Disconnected));
        assert!(f.local(dirty).exists());
        // Nothing to upload to while disconnected.
        f.edits.upload_now(dirty);
        assert_eq!(f.settle(dirty), Some(EditState::Disconnected));

        // Another site does not pick it up.
        f.edits.attach(&f.queue, "other".into());
        assert_eq!(f.state(dirty), Some(EditState::Disconnected));
        f.edits.detach();

        f.edits.attach(&f.queue, SITE.into());
        assert_eq!(f.state(dirty), Some(EditState::Dirty));
        f.edits.upload_now(dirty);
        assert_eq!(f.settle(dirty), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/b.txt").unwrap(), b"b2");
    }

    #[test]
    fn detach_ends_session_after_running_upload() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        let data = vec![b'd'; 64 * 1024];
        f.save(id, &data);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        f.edits.detach();
        assert_eq!(f.state(id), Some(EditState::Uploading));
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), data);
        assert!(!f.cache_root.join(id.0.to_string()).exists());
    }

    #[test]
    fn detach_after_upload_now_during_upload_ends_session() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        let data = vec![b'u'; 64 * 1024];
        f.save(id, &data);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        // Disconnect with "Upload" while it runs, and a late report of the
        // same save: nothing new, so the session still ends.
        f.edits.upload_now(id);
        f.edits.detach();
        f.edits.file_changed(id);
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), data);
    }

    #[test]
    fn detached_queue_is_held_through_foreign_change_question() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        assert!(!f.edits.holds_queue(&f.queue), "an open session alone holds nothing");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Dirty));

        // Disconnect with "Upload": queued, then detached at once.
        f.server.set_file("/srv/index.php", b"<?php foreign", 5_000);
        f.prompter.hold_overwrite.store(true, Ordering::SeqCst);
        f.edits.upload_now(id);
        f.edits.detach();
        assert!(f.edits.holds_queue(&f.queue));
        // The worker skips it and the question stays open: still held.
        wait_until("foreign change question", || f.prompter.overwrite_calls() == 1);
        wait_until("skipped", || f.transfers.has(&QueueEvent::Drained));
        assert!(f.edits.holds_queue(&f.queue));

        f.prompter.answer_overwrite(true);
        f.prompter.hold_overwrite.store(false, Ordering::SeqCst);
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        assert!(!f.edits.holds_queue(&f.queue));
    }

    #[test]
    fn detached_queue_is_released_after_refused_overwrite() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Dirty));

        f.server.set_file("/srv/index.php", b"<?php foreign", 5_000);
        f.prompter.answer_overwrite(false);
        f.edits.upload_now(id);
        f.edits.detach();
        assert!(f.edits.holds_queue(&f.queue));
        wait_until("refused overwrite", || f.state(id) == Some(EditState::Disconnected) && f.edits.settled());
        assert_eq!(f.prompter.overwrite_calls(), 1);
        assert!(!f.edits.holds_queue(&f.queue), "an unsent session holds nothing");
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php foreign");
    }

    #[test]
    fn detached_queue_is_released_after_failed_upload() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(id, b"<?php 2");
        assert_eq!(f.settle(id), Some(EditState::Dirty));

        f.server.fail_next_transfer();
        f.edits.upload_now(id);
        f.edits.detach();
        assert!(f.edits.holds_queue(&f.queue));
        wait_until("failed upload", || f.state(id) == Some(EditState::Disconnected) && f.edits.settled());
        assert!(!f.edits.holds_queue(&f.queue), "an unsent session holds nothing");
    }

    #[test]
    fn upload_now_resumes_paused_upload_before_detach() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        let data = vec![b'r'; 64 * 1024];
        f.save(id, &data);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        let upload = f.transfers.added(Direction::Upload)[0];
        assert!(f.queue.pause(upload));
        wait_until("paused", || f.state(id) == Some(EditState::Paused));

        f.edits.upload_now(id);
        assert_eq!(f.state(id), Some(EditState::Uploading));
        f.edits.detach();
        assert!(f.edits.holds_queue(&f.queue));
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), data);
        assert_eq!(f.transfers.added(Direction::Upload).len(), 1);
        assert!(!f.edits.holds_queue(&f.queue));
    }

    #[test]
    fn unsent_includes_unreported_save() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        assert!(f.edits.unsent().is_empty());
        // Saved in the editor, but the frontend has not reported it yet
        // (its quiet second, or no folder monitor at all).
        std::fs::write(f.local(id), b"<?php 2").unwrap();
        assert_eq!(f.edits.unsent().iter().map(|i| i.id).collect::<Vec<_>>(), vec![id]);
        // The same content as on the server again: nothing to lose.
        std::fs::write(f.local(id), b"<?php 1").unwrap();
        assert!(f.edits.unsent().is_empty());
    }

    #[test]
    fn detach_keeps_unreported_save() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        std::fs::write(f.local(id), b"<?php 2").unwrap();
        // A broken connection detaches without asking.
        f.edits.detach();
        assert_eq!(f.state(id), Some(EditState::Disconnected));
        assert_eq!(std::fs::read(f.local(id)).unwrap(), b"<?php 2");
        f.edits.attach(&f.queue, SITE.into());
        f.edits.upload_now(id);
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
    }

    #[test]
    fn unsent_includes_session_with_open_question() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.prompter.hold_upload.store(true, Ordering::SeqCst);
        f.save(id, b"<?php 2");
        wait_until("upload question", || f.prompter.upload_calls() == 1);
        // Back to the server's content while the question is open: only
        // the open question makes it unsent.
        std::fs::write(f.local(id), b"<?php 1").unwrap();
        assert_eq!(f.state(id), Some(EditState::Open));
        assert_eq!(f.edits.unsent().iter().map(|i| i.id).collect::<Vec<_>>(), vec![id]);
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.prompter.hold_upload.store(false, Ordering::SeqCst);
        f.settle(id);
    }

    #[test]
    fn unreadable_save_is_reported() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        std::fs::remove_file(f.local(id)).unwrap();
        f.edits.file_changed(id);
        assert!(matches!(f.settle(id), Some(EditState::Failed(e)) if !e.is_empty()));
        assert_eq!(f.prompter.upload_calls(), 0);
    }

    /// Open `/srv/index.php`, save `data` and refuse the upload.
    fn dirty(f: &Fixture, data: &[u8]) -> EditId {
        let id = f.open("/srv/index.php");
        f.prompter.answer_upload(UploadAnswer::Skip);
        f.save(id, data);
        assert_eq!(f.settle(id), Some(EditState::Dirty));
        id
    }

    #[test]
    fn close_after_upload_ends_once_uploaded() {
        let f = fixture(server());
        let id = dirty(&f, b"<?php 2");
        let dir = f.cache_root.join(id.0.to_string());
        f.edits.close_after_upload(id);
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.observer.removed(id), Some(None));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        assert!(!dir.exists());
        assert_eq!(f.prompter.upload_calls(), 1, "no second question");
    }

    #[test]
    fn close_after_upload_sends_save_during_upload_first() {
        let f = fixture(server());
        let id = dirty(&f, &vec![b'a'; 64 * 1024]);
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.edits.close_after_upload(id);
        wait_until("upload to start", || {
            f.transfers.added(Direction::Upload).first().is_some_and(|u| f.transfers.progressed(*u))
        });
        f.save(id, b"<?php c");
        assert!(f.observer.removed(id).is_none());
        wait_until("session to end", || f.observer.removed(id).is_some());
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php c");
        assert_eq!(f.transfers.added(Direction::Upload).len(), 2);
        assert_eq!(f.prompter.upload_calls(), 1, "no question for the save during it");
    }

    #[test]
    fn close_after_failed_upload_keeps_session() {
        let f = fixture(server());
        let id = dirty(&f, b"<?php 2");
        f.server.fail_next_transfer();
        f.edits.close_after_upload(id);
        assert!(matches!(f.settle(id), Some(EditState::Failed(_))));
        assert_eq!(f.edits.unsent().len(), 1);

        // Uploading it later keeps the session: the close was for that try.
        f.edits.upload_now(id);
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php 2");
        assert_eq!(f.observer.removed(id), None);
    }

    #[test]
    fn close_after_refused_overwrite_keeps_session() {
        let f = fixture(server());
        let id = dirty(&f, b"<?php 2");
        f.server.set_file("/srv/index.php", b"<?php foreign", 5_000);
        f.prompter.answer_overwrite(false);
        f.edits.close_after_upload(id);
        assert_eq!(f.settle(id), Some(EditState::Dirty));
        assert_eq!(f.observer.removed(id), None);
        assert_eq!(f.server.file("/srv/index.php").unwrap(), b"<?php foreign");
    }

    #[test]
    fn edit_reopens_editor_of_failed_session() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.fail_next_transfer();
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, b"<?php 2");
        assert!(matches!(f.settle(id), Some(EditState::Failed(_))));
        assert_eq!(f.edits.open("/srv/index.php"), Some(id));
        assert_eq!(f.observer.opened(id).len(), 2);
        assert_eq!(f.transfers.added(Direction::Download).len(), 1, "no second download");
    }

    #[test]
    fn close_removes_cache_folder() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        let dir = f.cache_root.join(id.0.to_string());
        assert!(dir.exists());
        f.edits.close(id);
        assert!(!dir.exists());
        assert!(f.edits.sessions().is_empty());
        assert_eq!(f.observer.removed(id), Some(None));
    }

    #[test]
    fn close_cancels_running_upload() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        f.server.set_chunk_delay(Duration::from_millis(20));
        f.prompter.answer_upload(UploadAnswer::Upload { dont_ask_again: false });
        f.save(id, &vec![b'a'; 64 * 1024]);
        let upload = {
            wait_until("upload to start", || !f.transfers.added(Direction::Upload).is_empty());
            f.transfers.added(Direction::Upload)[0]
        };
        f.edits.close(id);
        assert!(f.edits.sessions().is_empty());
        wait_until("upload cancelled", || f.transfers.has(&QueueEvent::Status(upload, Status::Cancelled)));
        assert!(!f.cache_root.join(id.0.to_string()).exists());
    }

    #[test]
    fn discard_all_removes_cache_root() {
        let f = fixture(server().with_file("/srv/b.txt", b"b", 1_000));
        let a = f.open("/srv/index.php");
        let b = f.open("/srv/b.txt");
        assert!(f.cache_root.exists());
        f.edits.discard_all();
        assert!(f.edits.sessions().is_empty());
        assert!(!f.cache_root.exists());
        assert!(f.observer.removed(a).is_some());
        assert!(f.observer.removed(b).is_some());
    }

    #[test]
    fn queue_observer_forwards_everything() {
        let f = fixture(server());
        let id = f.open("/srv/index.php");
        let download = f.transfers.added(Direction::Download)[0];
        wait_until("drained", || f.transfers.has(&QueueEvent::Drained));
        assert!(f.transfers.has(&QueueEvent::Status(download, Status::Active)));
        assert!(f.transfers.has(&QueueEvent::Status(download, Status::Completed)));
        assert!(f.transfers.progressed(download));

        // "Clear finished" removes the item but leaves the session alone.
        assert_eq!(f.queue.clear_finished(), vec![download]);
        assert!(f.transfers.has(&QueueEvent::Removed(download)));
        assert_eq!(f.settle(id), Some(EditState::Open));
        assert_eq!(f.observer.removed(id), None);
    }
}
