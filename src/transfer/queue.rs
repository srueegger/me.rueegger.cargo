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
    Conflict(String, async_channel::Sender<Option<ConflictResolution>>),
}

/// Runs on tokio threads; only forwards into the channel.
struct ChannelBridge {
    tx: async_channel::Sender<QueueEvent>,
}

impl TransferObserver for ChannelBridge {
    fn item_added(&self, info: TransferInfo) {
        let _ = self.tx.try_send(QueueEvent::Added(info));
    }
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
        let _ = self.tx.try_send(QueueEvent::Status(id, status, error));
    }
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>) {
        let _ = self.tx.try_send(QueueEvent::Progress(id, bytes_transferred, total_bytes));
    }
    fn queue_drained(&self, summary: QueueSummary) {
        let _ = self.tx.try_send(QueueEvent::Drained(summary));
    }
}

#[async_trait::async_trait]
impl ConflictResolver for ChannelBridge {
    async fn resolve(&self, filename: &str) -> Option<ConflictResolution> {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        self.tx
            .try_send(QueueEvent::Conflict(filename.to_string(), reply_tx))
            .ok()?;
        reply_rx.recv().await.ok().flatten()
    }
}

pub struct GtkTransferQueue {
    store: gio::ListStore,
    items: RefCell<HashMap<TransferId, TransferItem>>,
    core: RefCell<Option<Arc<TransferQueue>>>,
    bridge: Arc<ChannelBridge>,
    hold_guard: RefCell<Option<gio::ApplicationHoldGuard>>,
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
            core: RefCell::new(None),
            bridge: Arc::new(ChannelBridge { tx }),
            hold_guard: RefCell::new(None),
        });

        let queue_weak = Rc::downgrade(&queue);
        let window_weak = window.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                let (Some(queue), Some(window)) = (queue_weak.upgrade(), window_weak.upgrade())
                else {
                    return;
                };
                queue.handle(&window, event).await;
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
        let bridge = self.bridge.clone();
        *self.core.borrow_mut() = Some(TransferQueue::new(conn, bridge.clone(), bridge));
    }

    /// Forget the core queue of a closed connection. Transfers still running
    /// in it keep reporting until they end.
    pub fn detach(&self) {
        self.core.borrow_mut().take();
    }

    pub fn enqueue(&self, requests: Vec<TransferRequest>) {
        if let Some(core) = self.core.borrow().as_ref() {
            core.enqueue(requests);
        }
    }

    /// Remove completed, failed and skipped transfers from the list.
    pub fn clear_completed(&self) {
        if let Some(core) = self.core.borrow().as_ref() {
            core.clear_finished();
        }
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

    async fn handle(&self, window: &CargoWindow, event: QueueEvent) {
        match event {
            QueueEvent::Added(info) => {
                let item = TransferItem::new(info.id, &info.request);
                self.store.append(&item);
                self.items.borrow_mut().insert(info.id, item);
                // Keep the application alive while transfers are active
                if self.hold_guard.borrow().is_none() {
                    if let Some(app) = gio::Application::default() {
                        *self.hold_guard.borrow_mut() = Some(app.hold());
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
                if matches!(status, Status::Completed | Status::Failed) {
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
            QueueEvent::Conflict(filename, reply) => {
                let answer = dialogs::show_overwrite_dialog(window, &filename).await;
                let _ = reply.send(answer).await;
            }
            QueueEvent::Drained(summary) => {
                send_completion_notification(&summary);
                self.clear_completed();
                // Release the application hold now that transfers are done
                self.hold_guard.borrow_mut().take();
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
