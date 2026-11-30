// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use cargo_core::format::format_size;
use gettextrs::gettext;
use gtk::prelude::*;
use libadwaita as adw;
use adw::prelude::*;

// The decision logic and these types live in the core.
pub use cargo_core::transfer::{ConflictAction, ConflictResolution};

/// Show an overwrite confirmation dialog for the given filename, with the
/// sizes of source and destination (`None`: unknown). "Resume" is offered
/// only when the destination is smaller than the source.
/// Returns `None` if the dialog was dismissed (treated as Skip).
pub async fn show_overwrite_dialog(
    window: &impl IsA<gtk::Widget>,
    filename: &str,
    source_size: u64,
    dest_size: Option<u64>,
) -> Option<ConflictResolution> {
    let (tx, rx) = async_channel::bounded::<Option<ConflictResolution>>(1);

    let radio_overwrite = gtk::CheckButton::with_label(&gettext("Overwrite"));
    let radio_resume = gtk::CheckButton::with_label(&gettext("Resume"));
    radio_resume.set_group(Some(&radio_overwrite));
    let can_resume = dest_size.is_some_and(|dest| dest < source_size);
    let radio_size = gtk::CheckButton::with_label(&gettext("Overwrite if size differs"));
    radio_size.set_group(Some(&radio_overwrite));
    let radio_newer = gtk::CheckButton::with_label(&gettext("Overwrite if source is newer"));
    radio_newer.set_group(Some(&radio_overwrite));
    let radio_skip = gtk::CheckButton::with_label(&gettext("Skip"));
    radio_skip.set_group(Some(&radio_overwrite));
    let radio_rename = gtk::CheckButton::with_label(&gettext("Rename (append number)"));
    radio_rename.set_group(Some(&radio_overwrite));

    radio_overwrite.set_active(true);

    let apply_check = gtk::CheckButton::with_label(&gettext("Apply to current queue"));

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
    vbox.set_margin_top(12);
    vbox.set_margin_bottom(4);
    vbox.set_margin_start(12);
    vbox.set_margin_end(12);
    vbox.append(&radio_overwrite);
    if can_resume {
        vbox.append(&radio_resume);
    }
    vbox.append(&radio_size);
    vbox.append(&radio_newer);
    vbox.append(&radio_skip);
    vbox.append(&radio_rename);

    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    separator.set_margin_top(4);
    separator.set_margin_bottom(4);
    vbox.append(&separator);
    vbox.append(&apply_check);

    let dialog = adw::AlertDialog::builder()
        .heading(gettext("File already exists"))
        .body(format!(
            "{}\n\n{}",
            gettext("The file '%s' already exists at the destination. What would you like to do?")
                .replace("%s", filename),
            sizes_label(source_size, dest_size),
        ))
        .build();

    dialog.set_extra_child(Some(&vbox));
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("ok", &gettext("OK"));
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");

    dialog.connect_response(None, move |_dialog, response| {
        let result = if response == "ok" {
            let action = if can_resume && radio_resume.is_active() {
                ConflictAction::Resume
            } else if radio_size.is_active() {
                ConflictAction::OverwriteIfSizeDiffers
            } else if radio_newer.is_active() {
                ConflictAction::OverwriteIfNewer
            } else if radio_skip.is_active() {
                ConflictAction::Skip
            } else if radio_rename.is_active() {
                ConflictAction::Rename
            } else {
                ConflictAction::Overwrite
            };
            Some(ConflictResolution {
                action,
                apply_to_queue: apply_check.is_active(),
            })
        } else {
            None
        };
        let _ = tx.send_blocking(result);
    });

    dialog.present(Some(window));

    rx.recv().await.unwrap_or(None)
}

/// "Source: 2.0 MB · Destination: 1.2 MB".
fn sizes_label(source_size: u64, dest_size: Option<u64>) -> String {
    let dest = dest_size.map(format_size).unwrap_or_else(|| gettext("unknown"));
    gettext("Source: %s · Destination: %s")
        .replacen("%s", &format_size(source_size), 1)
        .replacen("%s", &dest, 1)
}
