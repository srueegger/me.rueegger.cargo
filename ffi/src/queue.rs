// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! The transfer queue and the traits the Swift side implements for it.

use std::path::PathBuf;
use std::sync::Arc;

use cargo_core::transfer::{
    ConflictAction, ConflictResolution, ConflictResolver, Direction, QueueSummary, Selection,
    Overwrite, Status, TransferId, TransferInfo, TransferObserver, TransferQueue, TransferRequest,
};

use crate::{FfiConnection, FfiEditSessions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDirection {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiStatus {
    Queued,
    Active,
    Completed,
    Failed,
    Skipped,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiConflictAction {
    Overwrite,
    OverwriteIfSizeDiffers,
    OverwriteIfNewer,
    Skip,
    Rename,
    /// Continue a partial destination; the core overwrites when that is unsafe.
    Resume,
}

/// One selected entry in a file list, before folders are expanded.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSelection {
    pub name: String,
    pub is_dir: bool,
}

/// Replace the destination without asking, mirroring [`Overwrite`].
#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum FfiOverwrite {
    /// Replace the destination, or create it.
    Always,
    /// Replace it only while it still has this size and modification time;
    /// otherwise the item is skipped with [`remote_changed_note`].
    IfUnchanged { size: u64, modified: Option<i64> },
}

/// One file to transfer.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiTransferRequest {
    pub filename: String,
    pub local_path: String,
    pub remote_path: String,
    pub direction: FfiDirection,
    /// `None`: ask the conflict resolver when the destination exists.
    #[uniffi(default = None)]
    pub overwrite: Option<FfiOverwrite>,
}

/// The last completed transfer of a round.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiCompletedTransfer {
    pub filename: String,
    pub direction: FfiDirection,
}

/// What a finished round achieved, mirroring [`QueueSummary`].
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSummary {
    pub uploads_completed: u32,
    pub downloads_completed: u32,
    pub failed: u32,
    pub last_completed: Option<FfiCompletedTransfer>,
}

/// The user's answer when a destination already exists.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiConflictAnswer {
    pub action: FfiConflictAction,
    /// Use this answer for the rest of the current round.
    pub apply_to_queue: bool,
}

/// Receives everything the queue does, like [`TransferObserver`].
///
/// Called on a tokio thread, partly while the queue's lock is held: return
/// quickly, do not call back into the queue, hop to the main actor yourself.
#[uniffi::export(with_foreign)]
pub trait FfiTransferObserver: Send + Sync {
    /// A new item was queued (its status is `Queued`).
    fn item_added(&self, id: u64, request: FfiTransferRequest);
    fn status_changed(&self, id: u64, status: FfiStatus, error: Option<String>);
    /// `bytes_per_second` is `None` until a speed is known.
    fn progress(&self, id: u64, bytes_transferred: u64, total_bytes: Option<u64>, bytes_per_second: Option<u64>);
    /// An item left the queue (removed, cleared or discarded).
    fn item_removed(&self, id: u64);
    /// No queued item is left. `summary` covers only this round.
    fn queue_drained(&self, summary: FfiSummary);
}

/// Asks what to do with an existing destination, like [`ConflictResolver`].
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait FfiConflictResolver: Send + Sync {
    /// `dest_size` is `None` when the destination size is unknown.
    /// `None` (dialog closed) skips the file and is not remembered.
    async fn resolve(&self, filename: String, source_size: u64, dest_size: Option<u64>) -> Option<FfiConflictAnswer>;
}

/// Sequential transfer queue for one connection.
#[derive(uniffi::Object)]
pub struct FfiTransferQueue {
    queue: Arc<TransferQueue>,
}

impl FfiTransferQueue {
    pub(crate) fn core(&self) -> &Arc<TransferQueue> {
        &self.queue
    }
}

#[uniffi::export]
impl FfiTransferQueue {
    /// With `edits`, the queue also reports to those edit sessions (call
    /// [`FfiEditSessions::attach`] with the queue afterwards).
    #[uniffi::constructor(default(edits = None))]
    pub fn new(
        connection: Arc<FfiConnection>,
        observer: Arc<dyn FfiTransferObserver>,
        resolver: Arc<dyn FfiConflictResolver>,
        edits: Option<Arc<FfiEditSessions>>,
    ) -> Arc<Self> {
        let observer: Arc<dyn TransferObserver> = Arc::new(ObserverBridge(observer));
        let observer = match edits {
            Some(edits) => edits.core().queue_observer(observer),
            None => observer,
        };
        let queue = TransferQueue::new(
            connection.handle().clone(),
            observer,
            Arc::new(ResolverBridge(resolver)),
        );
        Arc::new(Self { queue })
    }

    /// Append `requests` and start working if idle.
    pub fn enqueue(&self, requests: Vec<FfiTransferRequest>) -> Vec<u64> {
        ids(self.queue.enqueue(requests.into_iter().map(Into::into).collect()))
    }

    /// Insert `requests` before the first waiting item.
    pub fn enqueue_front(&self, requests: Vec<FfiTransferRequest>) -> Vec<u64> {
        ids(self.queue.enqueue_front(requests.into_iter().map(Into::into).collect()))
    }

    /// Pause a queued or running item. `false` if it cannot be paused.
    pub fn pause(&self, id: u64) -> bool {
        self.queue.pause(TransferId(id))
    }

    pub fn resume(&self, id: u64) -> bool {
        self.queue.resume(TransferId(id))
    }

    /// Cancel an item. Its partial file is deleted, also when it was
    /// overwriting a file that existed before: then the status arrives as
    /// `Cancelled` with the error [`overwritten_file_removed_note`].
    pub fn cancel(&self, id: u64) -> bool {
        self.queue.cancel(TransferId(id))
    }

    /// Queue a failed or cancelled item again.
    pub fn retry(&self, id: u64) -> bool {
        self.queue.retry(TransferId(id))
    }

    /// Remove one finished item (completed, skipped, failed or cancelled);
    /// queued, running and paused items stay. The observer gets
    /// `item_removed`.
    pub fn remove(&self, id: u64) -> bool {
        self.queue.remove(TransferId(id))
    }

    /// Pause everything queued or running; returns the affected ids.
    pub fn pause_all(&self) -> Vec<u64> {
        ids(self.queue.pause_all())
    }

    pub fn resume_all(&self) -> Vec<u64> {
        ids(self.queue.resume_all())
    }

    /// Remove completed and skipped items; returns their ids.
    pub fn clear_succeeded(&self) -> Vec<u64> {
        ids(self.queue.clear_succeeded())
    }

    /// Remove completed, failed, skipped and cancelled items; returns their ids.
    pub fn clear_finished(&self) -> Vec<u64> {
        ids(self.queue.clear_finished())
    }

    /// Remove paused, failed and cancelled items (disconnect, closing);
    /// their partial files stay. Completed and skipped items stay as well,
    /// running ones go on. Returns the ids.
    pub fn discard_inactive(&self) -> Vec<u64> {
        ids(self.queue.discard_inactive())
    }

    pub fn is_running(&self) -> bool {
        self.queue.is_running()
    }
}

/// The `error` of a `Cancelled` status that means: cancelling deleted a
/// file that existed before and was being overwritten. A token, not a
/// text; the app shows its own message for it.
#[uniffi::export]
pub fn overwritten_file_removed_note() -> String {
    cargo_core::transfer::OVERWRITTEN_FILE_REMOVED.to_string()
}

fn ids(ids: Vec<TransferId>) -> Vec<u64> {
    ids.into_iter().map(|id| id.0).collect()
}

struct ObserverBridge(Arc<dyn FfiTransferObserver>);

impl TransferObserver for ObserverBridge {
    fn item_added(&self, info: TransferInfo) {
        self.0.item_added(info.id.0, info.request.into());
    }
    fn status_changed(&self, id: TransferId, status: Status, error: Option<String>) {
        self.0.status_changed(id.0, status.into(), error);
    }
    fn progress(&self, id: TransferId, bytes_transferred: u64, total_bytes: Option<u64>, bytes_per_second: Option<u64>) {
        self.0.progress(id.0, bytes_transferred, total_bytes, bytes_per_second);
    }
    fn queue_drained(&self, summary: QueueSummary) {
        self.0.queue_drained(summary.into());
    }
    fn item_removed(&self, id: TransferId) {
        self.0.item_removed(id.0);
    }
}

struct ResolverBridge(Arc<dyn FfiConflictResolver>);

#[async_trait::async_trait]
impl ConflictResolver for ResolverBridge {
    async fn resolve(&self, filename: &str, source_size: u64, dest_size: Option<u64>) -> Option<ConflictResolution> {
        self.0.resolve(filename.to_string(), source_size, dest_size).await.map(Into::into)
    }
}

impl From<Direction> for FfiDirection {
    fn from(d: Direction) -> Self {
        match d {
            Direction::Upload => Self::Upload,
            Direction::Download => Self::Download,
        }
    }
}

impl From<FfiDirection> for Direction {
    fn from(d: FfiDirection) -> Self {
        match d {
            FfiDirection::Upload => Self::Upload,
            FfiDirection::Download => Self::Download,
        }
    }
}

impl From<Status> for FfiStatus {
    fn from(s: Status) -> Self {
        match s {
            Status::Queued => Self::Queued,
            Status::Active => Self::Active,
            Status::Completed => Self::Completed,
            Status::Failed => Self::Failed,
            Status::Skipped => Self::Skipped,
            Status::Paused => Self::Paused,
            Status::Cancelled => Self::Cancelled,
        }
    }
}

impl From<FfiConflictAction> for ConflictAction {
    fn from(a: FfiConflictAction) -> Self {
        match a {
            FfiConflictAction::Overwrite => Self::Overwrite,
            FfiConflictAction::OverwriteIfSizeDiffers => Self::OverwriteIfSizeDiffers,
            FfiConflictAction::OverwriteIfNewer => Self::OverwriteIfNewer,
            FfiConflictAction::Skip => Self::Skip,
            FfiConflictAction::Rename => Self::Rename,
            FfiConflictAction::Resume => Self::Resume,
        }
    }
}

impl From<FfiConflictAnswer> for ConflictResolution {
    fn from(a: FfiConflictAnswer) -> Self {
        Self { action: a.action.into(), apply_to_queue: a.apply_to_queue }
    }
}

impl From<FfiSelection> for Selection {
    fn from(s: FfiSelection) -> Self {
        Self { name: s.name, is_dir: s.is_dir }
    }
}

impl From<TransferRequest> for FfiTransferRequest {
    fn from(r: TransferRequest) -> Self {
        Self {
            filename: r.filename,
            local_path: r.local_path.display().to_string(),
            remote_path: r.remote_path,
            direction: r.direction.into(),
            overwrite: r.overwrite.map(Into::into),
        }
    }
}

impl From<Overwrite> for FfiOverwrite {
    fn from(o: Overwrite) -> Self {
        match o {
            Overwrite::Always => Self::Always,
            Overwrite::IfUnchanged { size, modified } => Self::IfUnchanged { size, modified },
        }
    }
}

impl From<FfiOverwrite> for Overwrite {
    fn from(o: FfiOverwrite) -> Self {
        match o {
            FfiOverwrite::Always => Self::Always,
            FfiOverwrite::IfUnchanged { size, modified } => Self::IfUnchanged { size, modified },
        }
    }
}

impl From<FfiTransferRequest> for TransferRequest {
    fn from(r: FfiTransferRequest) -> Self {
        Self {
            filename: r.filename,
            local_path: PathBuf::from(r.local_path),
            remote_path: r.remote_path,
            direction: r.direction.into(),
            overwrite: r.overwrite.map(Into::into),
        }
    }
}

impl From<QueueSummary> for FfiSummary {
    fn from(s: QueueSummary) -> Self {
        Self {
            uploads_completed: s.uploads_completed,
            downloads_completed: s.downloads_completed,
            failed: s.failed,
            last_completed: s
                .last_completed
                .map(|(filename, direction)| FfiCompletedTransfer { filename, direction: direction.into() }),
        }
    }
}
