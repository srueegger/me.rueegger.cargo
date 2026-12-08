use std::sync::Arc;

use gtk::{glib, prelude::*, subclass::prelude::*};
use libadwaita as adw;

use gettextrs::gettext;

use cargo_core::connection::ConnectionHandle;
use crate::dialogs::{self, GtkHostKeyVerifier, UnsentChoice};
use cargo_core::edit::EditState;
use crate::file_panel::PanelMode;
use cargo_core::sites::SiteProfile;

use super::CargoWindow;

impl CargoWindow {
    pub(crate) fn get_connection(&self) -> Option<Arc<ConnectionHandle>> {
        match &*self.imp().right_panel.imp().mode.borrow() {
            PanelMode::Remote(conn) => Some(conn.clone()),
            PanelMode::Local => None,
        }
    }

    /// Close the browse connection at the user's request, after asking
    /// about unsent changes of edited files.
    pub(crate) fn disconnect(&self) {
        self.leave_site(|window| window.close_connection());
    }

    /// The user leaves the connected site (disconnect or switch to another
    /// one). Edited files of this site with changes that are not on the
    /// server are asked about first: upload them (the uploads go on over
    /// the old queue after leaving), discard them, or cancel and stay.
    /// `then` runs unless the user cancels.
    fn leave_site(&self, then: impl FnOnce(&CargoWindow) + 'static) {
        let edits = self.imp().edit_sessions.get().unwrap();
        let unsent = match edits.site() {
            Some(site) => edits
                .unsent()
                .into_iter()
                .filter(|info| info.site_key == site && info.state != EditState::Disconnected)
                .collect(),
            None => Vec::new(),
        };
        if unsent.is_empty() {
            then(self);
            return;
        }
        let window_weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(window) = window_weak.upgrade() else { return };
            let names: Vec<String> = unsent.iter().map(|info| info.filename.clone()).collect();
            let choice = dialogs::ask_unsent_changes_dialog(&window, &names, true).await;
            let edits = window.imp().edit_sessions.get().unwrap();
            match choice {
                UnsentChoice::Cancel => return,
                UnsentChoice::Discard => unsent.iter().for_each(|info| edits.close(info.id)),
                // Dirty and failed ones are queued (so are saves not reported
                // yet), a paused upload resumes, a running one goes on. The queue is kept after the detach
                // until the sessions no longer need it (holds_queue); they
                // end once their uploads are done.
                UnsentChoice::Upload => unsent.iter().for_each(|info| edits.upload_now(info.id)),
            }
            then(&window);
        });
    }

    /// Close the browse connection. Paused, failed and cancelled transfers
    /// are dropped first; waiting and running ones go on over the queue's
    /// own connection. Edited files without unsent changes end.
    fn close_connection(&self) {
        let queue = self.imp().transfer_queue.get().unwrap();
        queue.detach();
        self.imp().edit_sessions.get().unwrap().detach();
        self.update_transfer_area();
        self.imp().right_panel.set_local_mode();
        self.set_transfer_buttons_sensitive(false);
        *self.imp().connected_site_id.borrow_mut() = None;
        self.populate_sidebar();
        let toast = adw::Toast::new(&gettext("Disconnected"));
        self.imp().toast_overlay.add_toast(toast);
    }

    /// The connection broke: no question; edited files with unsent changes
    /// stay as "Disconnected" and can be uploaded after reconnecting.
    fn connection_lost(&self) {
        let site = self.imp().edit_sessions.get().unwrap().site();
        self.close_connection();
        let names: Vec<String> = self
            .imp()
            .edit_sessions
            .get()
            .unwrap()
            .unsent()
            .into_iter()
            .filter(|info| Some(&info.site_key) == site.as_ref())
            .map(|info| info.filename)
            .collect();
        if !names.is_empty() {
            let text = gettext("Changes to %s were kept and can be uploaded after reconnecting")
                .replace("%s", &names.join(", "));
            let toast = adw::Toast::builder().title(text).timeout(10).build();
            self.imp().toast_overlay.add_toast(toast);
        }
    }

    pub(crate) fn setup_connection_error_handler(&self) {
        self.imp().right_panel.connect_closure(
            "connection-error",
            false,
            glib::closure_local!(
                #[weak(rename_to = window)]
                self,
                move |_panel: crate::file_panel::FilePanel, _msg: String| {
                    if window.get_connection().is_some() {
                        window.connection_lost();
                    }
                }
            ),
        );
    }

    /// Connect to `profile`. While another site is connected, unsent
    /// changes of its edited files are asked about first, as on a
    /// disconnect; "Cancel" keeps the current connection.
    pub(crate) fn initiate_connection(&self, profile: SiteProfile, password: Option<String>) {
        if self.get_connection().is_some() {
            self.leave_site(move |window| window.connect_to(profile, password));
        } else {
            self.connect_to(profile, password);
        }
    }

    fn connect_to(&self, profile: SiteProfile, password: Option<String>) {
        let config = profile.to_connection_config(password);
        let site_id = profile.id.clone();
        let local_dir = profile.local_dir.clone();
        let remote_dir = profile.remote_dir.clone();
        let sync_browsing = profile.sync_browsing;
        let imp = self.imp();

        // Show connecting state
        if let Some(store) = imp.right_panel.imp().list_store.get() {
            store.remove_all();
        }
        imp.right_panel.imp().status_label.set_label(&gettext("Connecting…"));

        let window_weak = self.downgrade();
        // Asks on this window about unknown or changed SFTP server keys,
        // also for the transfer connection opened later.
        let verifier = GtkHostKeyVerifier::new(self);

        glib::spawn_future_local(async move {
            match ConnectionHandle::connect(config, verifier).await {
                Ok(handle) => {
                    let Some(window) = window_weak.upgrade() else {
                        return;
                    };
                    let conn = Arc::new(handle);
                    // Leaving the previous site was asked about in
                    // leave_site; its uploading sessions keep their queue.
                    let edits = window.imp().edit_sessions.get().unwrap();
                    if edits.site().is_some() {
                        edits.detach();
                    }
                    let queue = window.imp().transfer_queue.get().unwrap().attach(conn.clone(), edits);
                    edits.attach(&queue, conn.host_label().to_string());
                    window.imp().right_panel.set_remote_mode(
                        conn,
                        remote_dir.as_deref(),
                    );
                    window.set_transfer_buttons_sensitive(true);

                    // Track connected site and update sidebar
                    *window.imp().connected_site_id.borrow_mut() = Some(site_id);
                    window.populate_sidebar();

                    // Apply profile directory settings
                    if let Some(ref dir) = local_dir {
                        let path = std::path::PathBuf::from(dir);
                        if path.is_dir() {
                            window.imp().left_panel.navigate_to(path);
                        }
                    }
                    if sync_browsing {
                        window.imp().sync_nav_button.set_active(true);
                    }

                    let toast = adw::Toast::new(&gettext("Connected"));
                    window.imp().toast_overlay.add_toast(toast);
                }
                Err(e) => {
                    let Some(window) = window_weak.upgrade() else {
                        return;
                    };
                    let err_msg = gettext("Connection failed: %s")
                        .replace("%s", &e.to_string());
                    window
                        .imp()
                        .right_panel
                        .imp()
                        .status_label
                        .set_label(&err_msg);
                    let toast = adw::Toast::builder()
                        .title(err_msg.clone())
                        .timeout(5)
                        .build();
                    window.imp().toast_overlay.add_toast(toast);
                }
            }
        });
    }
}
