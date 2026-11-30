// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Asks the user whether to trust an unknown or changed SFTP server key.

use std::sync::Arc;
use std::time::Duration;

use cargo_core::host_keys::{HostKey, HostKeyStatus, HostKeyVerifier};
use gettextrs::gettext;
use gtk::{glib, prelude::*};
use libadwaita as adw;
use adw::prelude::*;

/// How long a question may stay unanswered. Matches OpenSSH's default
/// `LoginGraceTime` (and the macOS bridge): the server drops the handshake
/// after that anyway. The dialog then closes and the key is not trusted.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

struct Question {
    host: String,
    port: u16,
    key: HostKey,
    changed: bool,
    reply: async_channel::Sender<bool>,
}

/// [`HostKeyVerifier`] that shows a dialog on `window`. Called on tokio
/// threads; the question travels to the GTK main loop through a channel.
///
/// It fails closed: a closed dialog, a window that is gone, an unanswered
/// dialog after [`ANSWER_TIMEOUT`] or a broken channel all mean "do not
/// trust".
pub struct GtkHostKeyVerifier {
    tx: async_channel::Sender<Question>,
}

impl GtkHostKeyVerifier {
    pub fn new(window: &impl IsA<gtk::Widget>) -> Arc<Self> {
        let (tx, rx) = async_channel::unbounded::<Question>();
        let window = window.as_ref().downgrade();
        glib::spawn_future_local(async move {
            while let Ok(question) = rx.recv().await {
                // Each question gets its own task, so one open dialog never
                // delays the answer (or the timeout) of another.
                let window = window.clone();
                glib::spawn_future_local(async move {
                    let trusted = match window.upgrade() {
                        Some(window) => ask(&window, &question).await,
                        None => false,
                    };
                    let _ = question.reply.try_send(trusted);
                });
            }
        });
        Arc::new(Self { tx })
    }
}

#[async_trait::async_trait]
impl HostKeyVerifier for GtkHostKeyVerifier {
    async fn verify(&self, host: &str, port: u16, key: &HostKey, status: HostKeyStatus) -> bool {
        let changed = match status {
            HostKeyStatus::Unknown => false,
            HostKeyStatus::Changed => true,
            // The core trusts a known key and refuses a revoked one without
            // asking; never trust a revoked one here either.
            HostKeyStatus::Known => return true,
            HostKeyStatus::Revoked => return false,
        };
        let (reply, answer) = async_channel::bounded(1);
        let question = Question { host: host.to_string(), port, key: key.clone(), changed, reply };
        if self.tx.send(question).await.is_err() {
            return false;
        }
        // The main loop answers within ANSWER_TIMEOUT or drops the sender.
        answer.recv().await.unwrap_or(false)
    }
}

/// Show the dialog and wait for the answer; `false` unless the user trusts
/// the key in time.
async fn ask(window: &gtk::Widget, question: &Question) -> bool {
    let host = if question.port == 22 {
        question.host.clone()
    } else {
        format!("{}:{}", question.host, question.port)
    };

    let dialog = if question.changed {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Server Key Has Changed"))
            .body(gettext(
                "Someone could be intercepting the connection. Only trust the new key if you know that the server was set up again.",
            ))
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("trust", &gettext("Trust New Key"));
        dialog.set_response_appearance("trust", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog
    } else {
        let dialog = adw::AlertDialog::builder()
            .heading(gettext("Unknown Server"))
            .body(gettext(
                "Cargo has not connected to this server before. Trust it only if the fingerprint matches the one of your server.",
            ))
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        dialog.add_response("trust", &gettext("Trust"));
        dialog.set_response_appearance("trust", adw::ResponseAppearance::Suggested);
        // Not Enter: the dialog follows an Enter in the connect flow, and
        // trusting must not happen without reading the fingerprint.
        dialog.set_default_response(Some("cancel"));
        dialog
    };
    dialog.set_close_response("cancel");
    dialog.set_extra_child(Some(&key_details(&host, &question.key)));

    // The first of response, close and timeout wins.
    let (tx, rx) = async_channel::bounded::<bool>(1);
    let on_response = tx.clone();
    dialog.connect_response(None, move |_, response| {
        let _ = on_response.try_send(response == "trust");
    });
    // Closed without a response, e.g. because the window went away. A
    // response button closes the dialog before it emits `response`, so the
    // fallback waits until that is through.
    dialog.connect_closed(move |_| {
        let tx = tx.clone();
        glib::idle_add_local_once(move || {
            let _ = tx.try_send(false);
        });
    });

    dialog.present(Some(window));
    match glib::future_with_timeout(ANSWER_TIMEOUT, async move { rx.recv().await }).await {
        Ok(answer) => answer.unwrap_or(false),
        Err(_) => {
            dialog.force_close();
            false
        }
    }
}

/// Host, key type and fingerprint, selectable so they can be compared.
fn key_details(host: &str, key: &HostKey) -> gtk::Widget {
    let grid = gtk::Grid::builder()
        .row_spacing(6)
        .column_spacing(12)
        .halign(gtk::Align::Center)
        .build();
    let rows = [
        (gettext("Server"), host.to_string()),
        (gettext("Key type"), key.key_type.clone()),
        (gettext("Fingerprint"), key.fingerprint.clone()),
    ];
    for (row, (name, value)) in rows.into_iter().enumerate() {
        let name = gtk::Label::builder().label(name).xalign(1.0).yalign(0.0).build();
        name.add_css_class("dimmed");
        let value = gtk::Label::builder()
            .label(value)
            .xalign(0.0)
            .selectable(true)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::Char)
            .max_width_chars(32)
            .build();
        // Selectable with the mouse, but the focus stays on the responses.
        value.set_focusable(false);
        value.add_css_class("monospace");
        grid.attach(&name, 0, row as i32, 1, 1);
        grid.attach(&value, 1, row as i32, 1, 1);
    }
    grid.upcast()
}
