// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Types shared by expansion, the queue and the frontends.

use std::path::PathBuf;

use super::ConflictAction;

/// Identifies one transfer within a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Direction {
    Upload,
    Download,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Queued,
    Active,
    Completed,
    Failed,
    Skipped,
    /// Stopped by the user; `resume` queues it again.
    Paused,
    /// Stopped for good by the user; `retry` queues it again.
    Cancelled,
}

/// One selected entry in a file list, before folders are expanded.
#[derive(Debug, Clone)]
pub struct Selection {
    pub name: String,
    pub is_dir: bool,
}

/// One file to transfer.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferRequest {
    pub filename: String,
    pub local_path: PathBuf,
    pub remote_path: String,
    pub direction: Direction,
    /// `None`: ask about an existing destination as usual.
    pub overwrite: Option<Overwrite>,
}

/// A transfer that replaces its destination without asking (the conflict
/// resolver is never consulted, a remembered answer does not apply).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Overwrite {
    /// Replace the destination, or create it.
    Always,
    /// Replace the destination only while it still has this size and
    /// modification time; otherwise (or when it is gone) the item is
    /// skipped with [`REMOTE_CHANGED`](super::REMOTE_CHANGED).
    IfUnchanged { size: u64, modified: Option<i64> },
}

/// The user's answer when a destination already exists.
#[derive(Debug, Clone)]
pub struct ConflictResolution {
    pub action: ConflictAction,
    pub apply_to_queue: bool,
}
