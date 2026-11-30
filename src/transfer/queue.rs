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

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use cargo_core::connection::ConnectionHandle;
use cargo_core::transfer::{
    ConflictResolution, ConflictResolver, Direction, QueueSummary, Status, TransferId,
    TransferInfo, TransferObserver, TransferQueue, TransferRequest,
};
use gettextrs::gettext;
use gtk::{gio, glib, prelude::*};

use crate::dialogs;
use crate::transfer::item::*;
use crate::window::CargoWindow;

/// Events from the core queue, delivered to the GTK main loop.
enum QueueEvent {
    Added(TransferInfo),
    Status(TransferId, Status, Option<String>),
    Progress(TransferId, u64, Option<u64>),
    Drained(QueueSummary),
    Removed(TransferId),
    Conflict(String, async_channel::Sender<Option<ConflictResolution>>),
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
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>, _bytes_per_second: Option<u64>) {
        self.send(QueueEvent::Progress(id, bytes_transferred, total_bytes));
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
    async fn resolve(&self, filename: &str, _source_size: u64, _dest_size: Option<u64>) -> Option<ConflictResolution> {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        if !self.send(QueueEvent::Conflict(filename.to_string(), reply_tx)) {
            return None;
        }
        reply_rx.recv().await.ok().flatten()
    }
}

pub struct GtkTransferQueue {
    store: gio::ListStore,
    items: RefCell<HashMap<TransferId, TransferItem>>,
    /// Queue of the current connection.
    current: RefCell<Option<(QueueTag, Arc<TransferQueue>)>>,
    /// Queues still working, including those of closed connections.
    cores: RefCell<HashMap<QueueTag, Arc<TransferQueue>>>,
    /// One application hold per queue with an active round.
    holds: RefCell<HashMap<QueueTag, gio::ApplicationHoldGuard>>,
    tx: async_channel::Sender<(QueueTag, QueueEvent)>,
    next_tag: std::cell::Cell<QueueTag>,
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
            tx,
            next_tag: std::cell::Cell::new(1),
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

    /// Start a core queue for a new connection.
    pub fn attach(&self, conn: Arc<ConnectionHandle>) {
        let tag = self.next_tag.get();
        self.next_tag.set(tag + 1);
        let bridge = Arc::new(ChannelBridge { tag, tx: self.tx.clone() });
        let core = TransferQueue::new(conn, bridge.clone(), bridge);
        self.cores.borrow_mut().insert(tag, core.clone());
        *self.current.borrow_mut() = Some((tag, core));
    }

    /// Stop using the current queue. Transfers still running in it keep
    /// reporting until its round ends.
    pub fn detach(&self) {
        if let Some((tag, core)) = self.current.borrow_mut().take() {
            if !core.is_running() {
                self.cores.borrow_mut().remove(&tag);
            }
        }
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

    /// Remove completed, failed and skipped transfers from the list.
    pub fn clear_completed(&self) {
        if let Some((_, core)) = self.current.borrow().as_ref() {
            core.clear_finished();
        }
        self.remove_finished_rows();
    }

    fn remove_finished_rows(&self) {
        let mut i = 0;
        while i < self.store.n_items() {
            let item: TransferItem = self.store.item(i).and_downcast().unwrap();
            if matches!(item.status(), STATUS_COMPLETED | STATUS_FAILED | STATUS_SKIPPED) {
                self.items.borrow_mut().remove(&TransferId(item.transfer_id()));
                self.store.remove(i);
            } else {
                i += 1;
            }
        }
    }

    fn item(&self, id: TransferId) -> Option<TransferItem> {
        self.items.borrow().get(&id).cloned()
    }

    async fn handle(&self, window: Option<&CargoWindow>, tag: QueueTag, event: QueueEvent) {
        match event {
            QueueEvent::Added(info) => {
                let item = TransferItem::new(info.id, &info.request);
                self.store.append(&item);
                self.items.borrow_mut().insert(info.id, item);
                // Keep the application alive while transfers are active
                if !self.holds.borrow().contains_key(&tag) {
                    if let Some(app) = gio::Application::default() {
                        self.holds.borrow_mut().insert(tag, app.hold());
                    }
                }
            }
            QueueEvent::Status(id, status, error) => {
                let Some(item) = self.item(id) else { return };
                if let Some(error) = error {
                    item.set_error_message(error);
                }
                if status == Status::Completed {
                    item.set_progress(1.0);
                }
                item.set_status(status_from(status));
                if let (Some(window), Status::Completed | Status::Failed) = (window, status) {
                    window.reload_after_transfer(item.direction());
                }
            }
            QueueEvent::Progress(id, bytes, total) => {
                let Some(item) = self.item(id) else { return };
                item.set_bytes_transferred(bytes);
                if let Some(total) = total {
                    item.set_total_bytes(total);
                    if total > 0 {
                        item.set_progress(bytes as f64 / total as f64);
                    }
                }
            }
            QueueEvent::Removed(id) => {
                if let Some(item) = self.items.borrow_mut().remove(&id) {
                    if let Some(position) = self.store.find(&item) {
                        self.store.remove(position);
                    }
                }
            }
            QueueEvent::Conflict(filename, reply) => {
                // Without a window nobody can answer: skip the file.
                let answer = match window {
                    Some(window) => dialogs::show_overwrite_dialog(window, &filename).await,
                    None => None,
                };
                let _ = reply.send(answer).await;
            }
            QueueEvent::Drained(summary) => {
                send_completion_notification(&summary);
                if let Some(core) = self.cores.borrow().get(&tag) {
                    core.clear_finished();
                }
                self.remove_finished_rows();
                let is_current = matches!(self.current.borrow().as_ref(), Some((t, _)) if *t == tag);
                if !is_current {
                    self.cores.borrow_mut().remove(&tag);
                }
                // Release this queue's application hold now that its round is done
                self.holds.borrow_mut().remove(&tag);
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
