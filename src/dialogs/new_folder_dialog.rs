// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use gettextrs::gettext;
use gtk::prelude::*;
use libadwaita as adw;
use adw::prelude::*;

/// Whether `name` can be used as the name of a new folder: not empty, not
/// only whitespace, no path separator, and neither `.` nor `..`.
pub fn valid_folder_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && !name.contains('/') && trimmed != "." && trimmed != ".."
}

/// Ask for the name of a new folder. Returns `Some(name)` if the user
/// confirmed, `None` if cancelled.
pub async fn show_new_folder_dialog(window: &impl IsA<gtk::Widget>) -> Option<String> {
    let (tx, rx) = async_channel::bounded::<Option<String>>(1);

    let default_name = gettext("New Folder");
    let entry = gtk::Entry::new();
    entry.set_text(&default_name);
    entry.set_margin_top(12);
    entry.set_margin_start(12);
    entry.set_margin_end(12);
    entry.set_activates_default(true);
    entry.select_region(0, -1);

    let dialog = adw::AlertDialog::builder()
        .heading(gettext("New Folder"))
        .build();

    dialog.set_extra_child(Some(&entry));
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("create", &gettext("Create"));
    dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("create"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("create", valid_folder_name(&default_name));

    let dialog_weak = dialog.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(d) = dialog_weak.upgrade() {
            d.set_response_enabled("create", valid_folder_name(entry.text().as_str()));
        }
    });

    let entry_clone = entry.clone();
    dialog.connect_response(None, move |_dialog, response| {
        let result = if response == "create" {
            let name = entry_clone.text().to_string();
            valid_folder_name(&name).then_some(name)
        } else {
            None
        };
        let _ = tx.send_blocking(result);
    });

    // Typing replaces the pre-filled name right away
    dialog.set_focus(Some(&entry));
    dialog.present(Some(window));

    rx.recv().await.unwrap_or(None)
}

#[cfg(test)]
mod tests {
    use super::valid_folder_name;

    #[test]
    fn valid_folder_name_rules() {
        assert!(valid_folder_name("Neuer Ordner"));
        assert!(!valid_folder_name(""));
        assert!(!valid_folder_name("   "));
        assert!(!valid_folder_name("a/b"));
        assert!(!valid_folder_name("."));
        assert!(!valid_folder_name(".."));
        assert!(valid_folder_name(".config"));
    }
}
