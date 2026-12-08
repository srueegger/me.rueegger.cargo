// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! GTK side of the transfer queue.
//!
//! The queue itself lives in `cargo-core` (one per connection). This type
//! mirrors its events into a `gio::ListStore` of `TransferItem`s, shows the
//! overwrite dialog when the core asks, reloads the destination panel after
//! each transfer and sends the notification when a round is done.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use cargo_core::connection::ConnectionHandle;
use cargo_core::transfer::{
    ConflictResolution, ConflictResolver, Direction, QueueSummary, Status, TransferId,
    TransferInfo, TransferObserver, TransferQueue, TransferRequest, OVERWRITTEN_FILE_REMOVED, REMOTE_CHANGED,
};
use gettextrs::gettext;
use gtk::{gio, glib, prelude::*};

use crate::dialogs;
use crate::edit::GtkEditSessions;
use crate::transfer::item::*;
use crate::window::CargoWindow;

/// Events from the core queue, delivered to the GTK main loop.
enum QueueEvent {
    Added(TransferInfo),
    Status(TransferId, Status, Option<String>),
    Progress(TransferId, u64, Option<u64>, Option<u64>),
    Drained(QueueSummary),
    Removed(TransferId),
    Conflict(ConflictQuestion, async_channel::Sender<Option<ConflictResolution>>),
}

struct ConflictQuestion {
    filename: String,
    source_size: u64,
    dest_size: Option<u64>,
}

/// Identifies the core queue (one per connection) an event came from.
type QueueTag = u64;

/// Runs on tokio threads; only forwards into the channel.
struct ChannelBridge {
    tag: QueueTag,
    tx: async_channel::Sender<(QueueTag, QueueEvent)>,
}

impl ChannelBridge {
    fn send(&self, event: QueueEvent) -> bool {
        self.tx.try_send((self.tag, event)).is_ok()
    }
}

impl TransferObserver for ChannelBridge {
    fn item_added(&self, info: TransferInfo) {
        self.send(QueueEvent::Added(info));
    }
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
        self.send(QueueEvent::Status(id, status, error));
    }
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>, bytes_per_second: Option<u64>) {
        self.send(QueueEvent::Progress(id, bytes_transferred, total_bytes, bytes_per_second));
    }
    fn queue_drained(&self, summary: QueueSummary) {
        self.send(QueueEvent::Drained(summary));
    }
    fn item_removed(&self, id: TransferId) {
        self.send(QueueEvent::Removed(id));
    }
}

#[async_trait::async_trait]
impl ConflictResolver for ChannelBridge {
    async fn resolve(&self, filename: &str, source_size: u64, dest_size: Option<u64>) -> Option<ConflictResolution> {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        let question = ConflictQuestion { filename: filename.to_string(), source_size, dest_size };
        if !self.send(QueueEvent::Conflict(question, reply_tx)) {
            return None;
        }
        reply_rx.recv().await.ok().flatten()
    }
}

/// What the "Pause All"/"Resume All" button in the queue header does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderAction {
    Pause,
    Resume,
    Hidden,
}

/// Pause while anything waits or runs, else resume what is paused.
pub fn queue_header_action(statuses: &[Status]) -> HeaderAction {
    if statuses.iter().any(|s| matches!(s, Status::Queued | Status::Active)) {
        HeaderAction::Pause
    } else if statuses.contains(&Status::Paused) {
        HeaderAction::Resume
    } else {
        HeaderAction::Hidden
    }
}

/// A row of a closed connection's queue in `status` is removed: it would
/// only go on by connecting again to a server the user left.
pub fn leaves_detached_queue(status: Status) -> bool {
    matches!(status, Status::Paused | Status::Failed | Status::Cancelled)
}

/// The text of a status's `error` from the core: its own messages are
/// passed on, its notes replaced by ours.
pub fn error_text(error: Option<String>) -> String {
    match error {
        Some(note) if note == OVERWRITTEN_FILE_REMOVED => {
            gettext("The existing file was overwritten and has been removed.")
        }
        // An edited file's upload skipped for a change on the server: the
        // edit session asks about it.
        Some(note) if note == REMOTE_CHANGED => String::new(),
        other => other.unwrap_or_default(),
    }
}

/// A queue that is no longer current goes once it has no rows, nothing
/// waits or runs in it, and nothing else still needs it.
pub fn forgettable(is_current: bool, has_rows: bool, running: bool, kept: bool) -> bool {
    !is_current && !has_rows && !running && !kept
}

/// Remaining time of a transfer: "12 s left", "3 min left", "1 h 5 min left".
pub fn format_remaining(secs: u64) -> String {
    if secs < 60 {
        gettext("%d s left").replace("%d", &secs.to_string())
    } else if secs < 60 * 60 {
        gettext("%d min left").replace("%d", &(secs / 60).to_string())
    } else {
        gettext("%d h %d min left")
            .replacen("%d", &(secs / 3600).to_string(), 1)
            .replacen("%d", &(secs % 3600 / 60).to_string(), 1)
    }
}

pub struct GtkTransferQueue {
    store: gio::ListStore,
    /// Every row, with the queue it belongs to.
    items: RefCell<HashMap<TransferId, (TransferItem, QueueTag)>>,
    /// Queue of the current connection.
    current: RefCell<Option<(QueueTag, Arc<TransferQueue>)>>,
    /// Queues with rows, including those of closed connections.
    cores: RefCell<HashMap<QueueTag, Arc<TransferQueue>>>,
    /// One application hold per queue while something in it waits or runs.
    holds: RefCell<HashMap<QueueTag, gio::ApplicationHoldGuard>>,
    /// Called after the rows or their statuses changed.
    on_changed: RefCell<Option<Box<dyn Fn()>>>,
    /// Whether a queue of a closed connection is still needed elsewhere.
    keep: RefCell<Option<Box<dyn Fn(&Arc<TransferQueue>) -> bool>>>,
    tx: async_channel::Sender<(QueueTag, QueueEvent)>,
    next_tag: Cell<QueueTag>,
}

impl std::fmt::Debug for GtkTransferQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GtkTransferQueue").finish_non_exhaustive()
    }
}

impl GtkTransferQueue {
    pub fn new(window: &CargoWindow) -> Rc<Self> {
        let (tx, rx) = async_channel::unbounded();
        let queue = Rc::new(Self {
            store: gio::ListStore::new::<TransferItem>(),
            items: RefCell::new(HashMap::new()),
            current: RefCell::new(None),
            cores: RefCell::new(HashMap::new()),
            holds: RefCell::new(HashMap::new()),
            on_changed: RefCell::new(None),
            keep: RefCell::new(None),
            tx,
            next_tag: Cell::new(1),
        });

        // The loop owns the queue, not the window: transfers keep running
        // and holding the application after the window is closed.
        let owned = queue.clone();
        let window_weak = window.downgrade();
        glib::spawn_future_local(async move {
            while let Ok((tag, event)) = rx.recv().await {
                owned.handle(window_weak.upgrade().as_ref(), tag, event).await;
            }
        });
        queue
    }

    pub fn store(&self) -> &gio::ListStore {
        &self.store
    }

    pub fn has_items(&self) -> bool {
        self.store.n_items() > 0
    }

    /// `f` runs after rows were added or removed or changed their status.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.on_changed.borrow_mut() = Some(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f();
        }
    }

    /// Start a core queue for a new connection. The previous one is
    /// detached first. The edit sessions follow the queue's events for
    /// their own items; the caller attaches them to the returned queue.
    pub fn attach(&self, conn: Arc<ConnectionHandle>, edits: &GtkEditSessions) -> Arc<TransferQueue> {
        self.detach();
        let tag = self.next_tag.get();
        self.next_tag.set(tag + 1);
        let bridge = Arc::new(ChannelBridge { tag, tx: self.tx.clone() });
        let observer = edits.queue_observer(bridge.clone());
        let core = TransferQueue::new(conn, observer, bridge);
        self.cores.borrow_mut().insert(tag, core.clone());
        *self.current.borrow_mut() = Some((tag, core.clone()));
        core
    }

    /// Stop using the current queue (disconnect or switch). Paused, failed
    /// and cancelled rows go; their partial files stay. Waiting and running
    /// transfers go on over the queue's own connection until its round ends.
    pub fn detach(&self) {
        let Some((tag, core)) = self.current.borrow_mut().take() else { return };
        let gone = core.discard_inactive();
        self.remove_rows(&gone);
        // The rest runs to its end; pausing it would leave a row that
        // could only go on by connecting again to the server just left.
        for (item, _) in self.items.borrow().values().filter(|(_, t)| *t == tag) {
            item.set_detached(true);
        }
        self.forget_if_done(tag);
        self.update_hold(tag);
        self.changed();
    }

    /// Like `detach`, for every queue: the window closes.
    pub fn discard_inactive(&self) {
        let cores: Vec<_> = self.cores.borrow().values().cloned().collect();
        for core in cores {
            let gone = core.discard_inactive();
            self.remove_rows(&gone);
        }
        self.changed();
    }

    /// Queue `requests` if `conn` is still the current connection; they were
    /// expanded against it. Returns false (nothing queued) otherwise.
    pub fn enqueue(&self, conn: &Arc<ConnectionHandle>, requests: Vec<TransferRequest>) -> bool {
        match self.current.borrow().as_ref() {
            Some((_, core)) if Arc::ptr_eq(core.connection(), conn) => {
                core.enqueue(requests);
                true
            }
            _ => false,
        }
    }

    /// Something waits or runs, in any queue. Paused rows do not count.
    pub fn is_running(&self) -> bool {
        self.cores.borrow().values().any(|core| core.is_running())
    }

    /// Statuses of the current connection's rows, for the header button.
    pub fn statuses(&self) -> Vec<Status> {
        let Some(tag) = self.current_tag() else { return Vec::new() };
        self.items
            .borrow()
            .values()
            .filter(|(_, t)| *t == tag)
            .map(|(item, _)| item.core_status())
            .collect()
    }

    fn current_tag(&self) -> Option<QueueTag> {
        self.current.borrow().as_ref().map(|(tag, _)| *tag)
    }

    fn current_core(&self) -> Option<Arc<TransferQueue>> {
        self.current.borrow().as_ref().map(|(_, core)| core.clone())
    }

    /// Run `action` on the core queue that owns `id`.
    fn with_core(&self, id: TransferId, action: impl FnOnce(&Arc<TransferQueue>) -> bool) -> bool {
        let Some(tag) = self.items.borrow().get(&id).map(|(_, tag)| *tag) else {
            return false;
        };
        let core = self.cores.borrow().get(&tag).cloned();
        core.is_some_and(|core| action(&core))
    }

    pub fn pause(&self, id: TransferId) {
        self.with_core(id, |core| core.pause(id));
    }

    pub fn resume(&self, id: TransferId) {
        self.with_core(id, |core| core.resume(id));
    }

    pub fn cancel(&self, id: TransferId) {
        self.with_core(id, |core| core.cancel(id));
    }

    pub fn retry(&self, id: TransferId) {
        self.with_core(id, |core| core.retry(id));
    }

    pub fn remove(&self, id: TransferId) {
        if self.with_core(id, |core| core.remove(id)) {
            self.remove_rows(&[id]);
            self.changed();
        }
    }

    fn all_cores(&self) -> Vec<Arc<TransferQueue>> {
        self.cores.borrow().values().cloned().collect()
    }

    /// Pause the current connection's transfers. Those of closed
    /// connections run to their end.
    pub fn pause_all(&self) {
        if let Some(core) = self.current_core() {
            core.pause_all();
        }
    }

    pub fn resume_all(&self) {
        if let Some(core) = self.current_core() {
            core.resume_all();
        }
    }

    /// Quitting: paused, failed and cancelled transfers are removed and
    /// keep their partial files, as on a disconnect; what waits or runs is
    /// cancelled.
    pub fn quit(&self) {
        for core in self.all_cores() {
            let gone = core.discard_inactive();
            self.remove_rows(&gone);
            core.cancel_running();
        }
        self.changed();
    }

    /// Remove completed, skipped, failed and cancelled transfers.
    pub fn clear_completed(&self) {
        for core in self.all_cores() {
            let gone = core.clear_finished();
            self.remove_rows(&gone);
        }
        self.changed();
    }

    /// Drop the rows of `ids`. The core reports the same removals as
    /// `item_removed` later; those find nothing left to do.
    fn remove_rows(&self, ids: &[TransferId]) {
        for id in ids {
            if let Some((item, _)) = self.items.borrow_mut().remove(id) {
                if let Some(position) = self.store.find(&item) {
                    self.store.remove(position);
                }
            }
        }
    }

    /// Forget a queue that is no longer current once it has no rows left.
    fn forget_if_done(&self, tag: QueueTag) {
        let is_current = matches!(self.current.borrow().as_ref(), Some((t, _)) if *t == tag);
        let has_rows = self.items.borrow().values().any(|(_, t)| *t == tag);
        // Rows of just queued items may still be on their way.
        let running = self.cores.borrow().get(&tag).is_some_and(|core| core.is_running());
        let kept = self.kept(tag);
        if forgettable(is_current, has_rows, running, kept) {
            self.cores.borrow_mut().remove(&tag);
        }
    }

    /// `keep` says whether something else (the edit sessions) still needs
    /// a queue of a closed connection.
    pub fn set_keep(&self, keep: impl Fn(&Arc<TransferQueue>) -> bool + 'static) {
        *self.keep.borrow_mut() = Some(Box::new(keep));
    }

    fn kept(&self, tag: QueueTag) -> bool {
        let Some(core) = self.cores.borrow().get(&tag).cloned() else { return false };
        self.keep.borrow().as_ref().is_some_and(|keep| keep(&core))
    }

    /// Forget the queues of closed connections that nothing needs any
    /// more, and release their holds (after the edit sessions changed).
    pub fn forget_unused(&self) {
        let tags: Vec<QueueTag> = self.cores.borrow().keys().copied().collect();
        for tag in tags {
            self.forget_if_done(tag);
            self.update_hold(tag);
        }
    }

    /// Hold the application while the queue has something waiting or
    /// running; a fully paused round does not keep the process alive.
    /// A queue the edit sessions still need (an upload asks about a change
    /// on the server) holds the application too.
    fn update_hold(&self, tag: QueueTag) {
        let running = self.cores.borrow().get(&tag).is_some_and(|core| core.is_running());
        if running || self.kept(tag) {
            if !self.holds.borrow().contains_key(&tag) {
                if let Some(app) = gio::Application::default() {
                    self.holds.borrow_mut().insert(tag, app.hold());
                }
            }
        } else {
            self.holds.borrow_mut().remove(&tag);
        }
    }

    fn item(&self, id: TransferId) -> Option<TransferItem> {
        self.items.borrow().get(&id).map(|(item, _)| item.clone())
    }

    async fn handle(&self, window: Option<&CargoWindow>, tag: QueueTag, event: QueueEvent) {
        match event {
            QueueEvent::Added(info) => {
                let item = TransferItem::new(info.id, &info.request);
                item.set_detached(self.current_tag() != Some(tag));
                self.store.append(&item);
                self.items.borrow_mut().insert(info.id, (item, tag));
                self.update_hold(tag);
                self.changed();
            }
            QueueEvent::Status(id, status, error) => {
                let Some(item) = self.item(id) else { return };
                item.set_error_message(error_text(error));
                match status {
                    Status::Completed => item.set_progress(1.0),
                    Status::Active => {}
                    // The next start measures its speed afresh.
                    _ => item.set_bytes_per_second(0),
                }
                item.set_status(status_from(status));
                if let (Some(window), Status::Completed | Status::Failed | Status::Paused | Status::Cancelled) =
                    (window, status)
                {
                    window.reload_after_transfer(item.direction());
                }
                // A row of a closed connection that stopped without
                // finishing goes, as on the disconnect itself.
                if self.current_tag() != Some(tag) && leaves_detached_queue(status) {
                    let core = self.cores.borrow().get(&tag).cloned();
                    if let Some(core) = core {
                        let gone = core.discard_inactive();
                        self.remove_rows(&gone);
                    }
                    self.forget_if_done(tag);
                }
                self.update_hold(tag);
                self.changed();
            }
            QueueEvent::Progress(id, bytes, total, speed) => {
                let Some(item) = self.item(id) else { return };
                item.set_bytes_transferred(bytes);
                item.set_bytes_per_second(speed.unwrap_or(0));
                if let Some(total) = total {
                    item.set_total_bytes(total);
                    if total > 0 {
                        item.set_progress(bytes as f64 / total as f64);
                    }
                }
            }
            QueueEvent::Removed(id) => {
                self.remove_rows(&[id]);
                self.forget_if_done(tag);
                self.update_hold(tag);
                self.changed();
            }
            QueueEvent::Conflict(question, reply) => {
                // Without a window nobody can answer: skip the file.
                let answer = match window {
                    Some(window) => {
                        dialogs::show_overwrite_dialog(
                            window,
                            &question.filename,
                            question.source_size,
                            question.dest_size,
                        )
                        .await
                    }
                    None => None,
                };
                let _ = reply.send(answer).await;
            }
            QueueEvent::Drained(summary) => {
                send_completion_notification(&summary);
                // Failed and cancelled rows stay for a retry. A queue of a
                // closed connection keeps nothing: a retry would connect
                // again to a server the user left.
                let is_current = matches!(self.current.borrow().as_ref(), Some((t, _)) if *t == tag);
                let core = self.cores.borrow().get(&tag).cloned();
                if let Some(core) = core {
                    let gone = core.clear_succeeded();
                    self.remove_rows(&gone);
                    if !is_current {
                        let gone = core.discard_inactive();
                        self.remove_rows(&gone);
                    }
                }
                self.forget_if_done(tag);
                self.update_hold(tag);
                self.changed();
            }
        }
    }
}

fn send_completion_notification(summary: &QueueSummary) {
    let Some(app) = gio::Application::default() else {
        return;
    };

    let completed_uploads = summary.uploads_completed;
    let completed_downloads = summary.downloads_completed;
    let failed = summary.failed;
    let (last_filename, last_direction) = summary
        .last_completed
        .clone()
        .unwrap_or((String::new(), Direction::Upload));

    let total_completed = completed_uploads + completed_downloads;
    if total_completed == 0 && failed == 0 {
        return;
    }

    let body = if failed > 0 && total_completed == 0 {
        gettext("Transfer failed")
    } else if total_completed == 1 && failed == 0 {
        if last_direction == Direction::Upload {
            gettext("'%s' successfully uploaded").replace("%s", &last_filename)
        } else {
            gettext("'%s' successfully downloaded").replace("%s", &last_filename)
        }
    } else if failed > 0 {
        gettext("Transfer completed with %d errors").replace("%d", &failed.to_string())
    } else if completed_downloads == 0 {
        gettext("All files successfully uploaded")
    } else if completed_uploads == 0 {
        gettext("All files successfully downloaded")
    } else {
        gettext("All files successfully transferred")
    };

    let notification = gio::Notification::new(&gettext("Transfer Complete"));
    notification.set_body(Some(&body));
    app.send_notification(Some("transfer-complete"), &notification);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_time_steps() {
        assert_eq!(format_remaining(0), "0 s left");
        assert_eq!(format_remaining(59), "59 s left");
        assert_eq!(format_remaining(60), "1 min left");
        assert_eq!(format_remaining(3599), "59 min left");
        assert_eq!(format_remaining(3600), "1 h 0 min left");
        assert_eq!(format_remaining(3600 + 5 * 60 + 59), "1 h 5 min left");
        assert_eq!(format_remaining(26 * 3600), "26 h 0 min left");
    }

    #[test]
    fn overwritten_note_gets_a_text() {
        assert_eq!(
            error_text(Some(OVERWRITTEN_FILE_REMOVED.into())),
            "The existing file was overwritten and has been removed."
        );
        assert_eq!(error_text(Some(REMOTE_CHANGED.into())), "");
        assert_eq!(error_text(Some("550 No such file".into())), "550 No such file");
        assert_eq!(error_text(None), "");
    }

    #[test]
    fn detached_rows_go_once_they_stop_unfinished() {
        use Status::*;
        for status in [Paused, Failed, Cancelled] {
            assert!(leaves_detached_queue(status), "{status:?}");
        }
        for status in [Queued, Active, Completed, Skipped] {
            assert!(!leaves_detached_queue(status), "{status:?}");
        }
    }

    #[test]
    fn idle_detached_queue_is_forgotten() {
        assert!(forgettable(false, false, false, false));
    }

    #[test]
    fn queue_is_kept_while_current_busy_or_needed() {
        assert!(!forgettable(true, false, false, false), "current");
        assert!(!forgettable(false, true, false, false), "rows");
        assert!(!forgettable(false, false, true, false), "running");
        assert!(!forgettable(false, false, false, true), "held by edit sessions");
    }

    #[test]
    fn header_pauses_while_anything_waits_or_runs() {
        use Status::*;
        assert_eq!(queue_header_action(&[Active, Paused]), HeaderAction::Pause);
        assert_eq!(queue_header_action(&[Completed, Queued]), HeaderAction::Pause);
    }

    #[test]
    fn header_resumes_a_paused_round() {
        use Status::*;
        assert_eq!(queue_header_action(&[Paused, Failed, Completed]), HeaderAction::Resume);
    }

    #[test]
    fn header_hidden_without_waiting_running_or_paused() {
        use Status::*;
        assert_eq!(queue_header_action(&[]), HeaderAction::Hidden);
        assert_eq!(
            queue_header_action(&[Completed, Failed, Skipped, Cancelled]),
            HeaderAction::Hidden
        );
    }
}
