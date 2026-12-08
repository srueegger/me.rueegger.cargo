// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! The questions of editing remote files.

use adw::prelude::*;
use cargo_core::edit::UploadAnswer;
use gettextrs::gettext;
use gtk::prelude::*;
use libadwaita as adw;

/// The sentence the quit question adds for edited files with changes that
/// were not uploaded.
pub fn unsent_quit_note(names: &[String]) -> String {
    gettext("Changes to these files were not uploaded and will be lost: %s").replace("%s", &names.join(", "))
}

/// The body of the question about unsent changes.
pub fn unsent_changes_body(names: &[String]) -> String {
    gettext("Changes to these files were not uploaded: %s").replace("%s", &names.join(", "))
}

/// Shows `dialog` and waits for its response id.
async fn response(dialog: &adw::AlertDialog, parent: &impl IsA<gtk::Widget>) -> String {
    dialog.clone().choose_future(Some(parent)).await.to_string()
}

/// "“index.php” was changed": upload the save? A closed dialog is
/// [`UploadAnswer::Skip`].
pub async fn ask_upload_dialog(parent: &impl IsA<gtk::Widget>, filename: &str) -> UploadAnswer {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("“%s” was changed").replace("%s", filename))
        .body(gettext("Upload the change to the server?"))
        .build();
    let check = gtk::CheckButton::with_label(&gettext("Don't ask again for this file"));
    check.set_halign(gtk::Align::Center);
    dialog.set_extra_child(Some(&check));
    dialog.add_response("skip", &gettext("Don't Upload"));
    dialog.add_response("upload", &gettext("Upload"));
    dialog.set_response_appearance("upload", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("upload"));
    dialog.set_close_response("skip");
    match response(&dialog, parent).await.as_str() {
        "upload" => UploadAnswer::Upload { dont_ask_again: check.is_active() },
        _ => UploadAnswer::Skip,
    }
}

/// "“index.php” was changed on the server": overwrite the other change?
/// A closed dialog is no.
pub async fn ask_overwrite_changed_dialog(parent: &impl IsA<gtk::Widget>, filename: &str) -> bool {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("“%s” was changed on the server").replace("%s", filename))
        .body(gettext(
            "Someone changed the file on the server since you opened it. Upload your change anyway and overwrite theirs?",
        ))
        .build();
    dialog.add_response("skip", &gettext("Don't Upload"));
    dialog.add_response("overwrite", &gettext("Overwrite"));
    dialog.set_response_appearance("overwrite", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("skip"));
    dialog.set_close_response("skip");
    response(&dialog, parent).await == "overwrite"
}

/// The answer to the question about unsent changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsentChoice {
    Cancel,
    Discard,
    Upload,
}

/// Disconnecting or closing a session with changes that are not on the
/// server: upload them, discard them, or cancel. Without `can_upload` only
/// discard and cancel are offered.
pub async fn ask_unsent_changes_dialog(
    parent: &impl IsA<gtk::Widget>,
    names: &[String],
    can_upload: bool,
) -> UnsentChoice {
    let dialog = adw::AlertDialog::builder()
        .heading(gettext("Changes Not Uploaded"))
        .body(unsent_changes_body(names))
        .build();
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("discard", &gettext("Discard"));
    dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    if can_upload {
        dialog.add_response("upload", &gettext("Upload"));
        dialog.set_response_appearance("upload", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("upload"));
    } else {
        dialog.set_default_response(Some("cancel"));
    }
    dialog.set_close_response("cancel");
    match response(&dialog, parent).await.as_str() {
        "discard" => UnsentChoice::Discard,
        "upload" => UnsentChoice::Upload,
        _ => UnsentChoice::Cancel,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsent_quit_note_lists_names() {
        let note = unsent_quit_note(&["a.php".into(), "b.css".into()]);
        assert!(note.contains("a.php"), "{note}");
        assert!(note.contains("b.css"), "{note}");
        assert!(note.starts_with("Changes to these files were not uploaded and will be lost: "), "{note}");
    }

    #[test]
    fn unsent_changes_body_lists_names() {
        let body = unsent_changes_body(&["index.php".into()]);
        assert_eq!(body, "Changes to these files were not uploaded: index.php");
    }
}
