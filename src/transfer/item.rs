// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use gettextrs::gettext;
use gtk::{glib, prelude::*, subclass::prelude::*};
use std::cell::{Cell, RefCell};

use cargo_core::format::format_size;
use cargo_core::transfer::{Direction, Status, TransferId, TransferRequest};

/// Transfer direction constants.
pub const DIRECTION_UPLOAD: u32 = 0;
pub const DIRECTION_DOWNLOAD: u32 = 1;

/// Transfer status constants.
pub const STATUS_QUEUED: u32 = 0;
pub const STATUS_ACTIVE: u32 = 1;
pub const STATUS_COMPLETED: u32 = 2;
pub const STATUS_FAILED: u32 = 3;
pub const STATUS_SKIPPED: u32 = 4;
pub const STATUS_PAUSED: u32 = 5;
pub const STATUS_CANCELLED: u32 = 6;

mod imp {
    use super::*;
    use glib::Properties;

    #[derive(Properties, Default)]
    #[properties(wrapper_type = super::TransferItem)]
    pub struct TransferItem {
        #[property(get, set)]
        transfer_id: Cell<u64>,

        #[property(get, set)]
        filename: RefCell<String>,

        #[property(get, set)]
        local_path: RefCell<String>,

        #[property(get, set)]
        remote_path: RefCell<String>,

        #[property(get, set)]
        direction: Cell<u32>,

        #[property(get, set)]
        status: Cell<u32>,

        #[property(get, set)]
        progress: Cell<f64>,

        #[property(get, set)]
        bytes_transferred: Cell<u64>,

        #[property(get, set)]
        total_bytes: Cell<u64>,

        #[property(get, set)]
        error_message: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TransferItem {
        const NAME: &'static str = "CargoTransferItem";
        type Type = super::TransferItem;
        type ParentType = glib::Object;
    }

    #[glib::derived_properties]
    impl ObjectImpl for TransferItem {}
}

glib::wrapper! {
    pub struct TransferItem(ObjectSubclass<imp::TransferItem>);
}

impl TransferItem {
    /// Mirror of a transfer in the core queue.
    pub fn new(id: TransferId, request: &TransferRequest) -> Self {
        let direction = match request.direction {
            Direction::Upload => DIRECTION_UPLOAD,
            Direction::Download => DIRECTION_DOWNLOAD,
        };
        glib::Object::builder()
            .property("transfer-id", id.0)
            .property("filename", &request.filename)
            .property("local-path", request.local_path.display().to_string())
            .property("remote-path", &request.remote_path)
            .property("direction", direction)
            .property("status", STATUS_QUEUED)
            .property("progress", 0.0f64)
            .property("bytes-transferred", 0u64)
            .property("total-bytes", 0u64)
            .build()
    }

    pub fn direction_icon(&self) -> &'static str {
        if self.direction() == DIRECTION_UPLOAD {
            "go-up-symbolic"
        } else {
            "go-down-symbolic"
        }
    }

    pub fn status_label(&self) -> String {
        match self.status() {
            STATUS_QUEUED => gettext("Queued"),
            STATUS_ACTIVE => {
                let pct = (self.progress() * 100.0) as u32;
                let transferred = format_size(self.bytes_transferred());
                let total = self.total_bytes();
                if total > 0 {
                    format!("{}% ({} / {})", pct, transferred, format_size(total))
                } else {
                    format!("{}% ({})", pct, transferred)
                }
            }
            STATUS_COMPLETED => gettext("Completed"),
            STATUS_FAILED => {
                let msg = self.error_message();
                if msg.is_empty() {
                    gettext("Failed")
                } else {
                    gettext("Failed: %s").replace("%s", &msg)
                }
            }
            STATUS_SKIPPED => gettext("Skipped"),
            _ => String::new(),
        }
    }
}


/// Map the core's status to the constants the row bindings use.
pub fn status_from(status: Status) -> u32 {
    match status {
        Status::Queued => STATUS_QUEUED,
        Status::Active => STATUS_ACTIVE,
        Status::Completed => STATUS_COMPLETED,
        Status::Failed => STATUS_FAILED,
        Status::Skipped => STATUS_SKIPPED,
        Status::Paused => STATUS_PAUSED,
        Status::Cancelled => STATUS_CANCELLED,
    }
}
