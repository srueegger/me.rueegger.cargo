use std::rc::Rc;

use gtk::{glib, prelude::*, subclass::prelude::*};
use libadwaita as adw;

use gettextrs::gettext;

use cargo_core::transfer::{expand, Direction, Selection, TransferId};

use cargo_core::edit::EditId;

use crate::dialogs::UnsentChoice;
use crate::edit::{EditRow, EditRowWidget};
use crate::transfer::item::*;
use crate::transfer::queue::{queue_header_action, HeaderAction};

use super::{CargoWindow, TransferDirection};

impl CargoWindow {
    pub(crate) fn setup_transfer_buttons(&self) {
        // Upload: selected files from left (local) → right (remote)
        self.imp().upload_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.on_upload_clicked();
            }
        ));

        // Download: selected files from right (remote) → left (local)
        self.imp().download_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.on_download_clicked();
            }
        ));

        // Clear completed transfers
        self.imp().clear_transfers_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.imp().transfer_queue.get().unwrap().clear_completed();
                window.update_transfer_area();
            }
        ));

        // Pause all / resume all, depending on what the queue holds
        self.imp().pause_all_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                let queue = window.imp().transfer_queue.get().unwrap();
                match queue_header_action(&queue.statuses()) {
                    HeaderAction::Pause => queue.pause_all(),
                    HeaderAction::Resume => queue.resume_all(),
                    HeaderAction::Hidden => {}
                }
            }
        ));
        self.imp().transfer_queue.get().unwrap().connect_changed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.update_pause_all_button()
        ));
    }

    fn update_pause_all_button(&self) {
        let button = &self.imp().pause_all_button;
        let label = match queue_header_action(&self.imp().transfer_queue.get().unwrap().statuses()) {
            HeaderAction::Pause => gettext("Pause All"),
            HeaderAction::Resume => gettext("Resume All"),
            HeaderAction::Hidden => {
                button.set_visible(false);
                return;
            }
        };
        button.set_label(&label);
        button.set_visible(true);
    }

    pub(crate) fn setup_transfer_queue_ui(&self) {
        let imp = self.imp();
        let queue = imp.transfer_queue.get().unwrap();

        // Set up the ListView model
        let selection = gtk::NoSelection::new(Some(queue.store().clone()));
        imp.transfer_list_view.set_model(Some(&selection));

        // Set up the factory for transfer rows
        let factory = gtk::SignalListItemFactory::new();
        let window_weak = self.downgrade();
        factory.connect_setup(move |_, list_item| {
            let list_item = list_item.downcast_ref::<gtk::ListItem>().unwrap();
            let row = TransferRow::new();

            // The buttons act on whatever item the row shows right now.
            for action in RowAction::ALL {
                let list_item_weak = list_item.downgrade();
                let window_weak = window_weak.clone();
                row.button(action).connect_clicked(move |_| {
                    let (Some(list_item), Some(window)) = (list_item_weak.upgrade(), window_weak.upgrade())
                    else {
                        return;
                    };
                    let Some(item) = list_item.item().and_downcast::<TransferItem>() else {
                        return;
                    };
                    let queue = window.imp().transfer_queue.get().unwrap();
                    let id = TransferId(item.transfer_id());
                    match action {
                        RowAction::Pause => queue.pause(id),
                        RowAction::Resume => queue.resume(id),
                        RowAction::Cancel => queue.cancel(id),
                        RowAction::Retry => queue.retry(id),
                        RowAction::Remove => queue.remove(id),
                    }
                });
            }

            list_item.set_child(Some(&row.container));
            unsafe {
                list_item.set_data("transfer-row", row);
            }
        });

        factory.connect_bind(|_, list_item| {
            let list_item = list_item.downcast_ref::<gtk::ListItem>().unwrap();
            let item: TransferItem = list_item.item().and_downcast().unwrap();
            let row = unsafe { list_item.data::<TransferRow>("transfer-row").unwrap().as_ref().clone() };

            row.icon.set_icon_name(Some(item.direction_icon()));
            row.filename.set_label(&item.filename());
            row.update(&item);

            // Any property change (progress, speed, status, error) updates
            // the row.
            let id = item.connect_notify_local(None, move |item, _| row.update(item));

            // Store the handler ID so unbind can disconnect it
            unsafe {
                list_item.set_data("signal-id", id);
            }
        });

        factory.connect_unbind(|_, list_item| {
            let list_item = list_item.downcast_ref::<gtk::ListItem>().unwrap();
            let item: TransferItem = list_item.item().and_downcast().unwrap();

            unsafe {
                if let Some(id) = list_item.steal_data::<glib::SignalHandlerId>("signal-id") {
                    item.disconnect(id);
                }
            }
        });

        imp.transfer_list_view.set_factory(Some(&factory));
    }

    /// The "Edited Files" section shows while there are sessions; the
    /// transfer area hides once neither sessions nor queue rows are left.
    pub(crate) fn update_transfer_area(&self) {
        let imp = self.imp();
        let has_sessions = imp.edit_sessions.get().unwrap().has_sessions();
        imp.edited_files_box.set_visible(has_sessions);
        if has_sessions {
            imp.transfer_revealer.set_reveal_child(true);
        } else if !imp.transfer_queue.get().unwrap().has_items() {
            imp.transfer_revealer.set_reveal_child(false);
        }
    }

    pub(crate) fn setup_edited_files_ui(&self) {
        let imp = self.imp();
        let edits = imp.edit_sessions.get().unwrap();
        let window_weak = self.downgrade();
        imp.edited_files_list.bind_model(Some(edits.store()), move |obj| {
            let obj = obj.downcast_ref::<glib::BoxedAnyObject>().unwrap();
            let row = obj.borrow::<EditRow>().clone();
            let widget = EditRowWidget::new(&row);
            let id = row.info.id;
            let weak = window_weak.clone();
            widget.upload.connect_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.imp().edit_sessions.get().unwrap().upload_now(id);
                }
            });
            let weak = window_weak.clone();
            widget.close.connect_clicked(move |_| {
                if let Some(window) = weak.upgrade() {
                    window.on_close_edit(id);
                }
            });
            widget.row.upcast()
        });
        edits.connect_changed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.update_transfer_area()
        ));
        // A detached queue stays while the edit sessions still upload or
        // ask over it; every report of theirs may let it go.
        let queue = imp.transfer_queue.get().unwrap();
        let edits_weak = Rc::downgrade(edits);
        queue.set_keep(move |core| edits_weak.upgrade().is_some_and(|edits| edits.holds_queue(core)));
        edits.connect_settled(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.imp().transfer_queue.get().unwrap().forget_unused()
        ));
    }

    /// "Close" on an edited file: ask first if its changes are not on the
    /// server (or still on their way, or saved but not reported yet).
    /// "Upload" uploads and then ends the session; if the upload fails or
    /// is refused, the session stays with its changes.
    fn on_close_edit(&self, id: EditId) {
        let edits = self.imp().edit_sessions.get().unwrap();
        if !edits.unsent().iter().any(|info| info.id == id) {
            edits.close(id);
            return;
        }
        let Some(info) = edits.session(id) else { return };
        let can_upload = edits.site().as_deref() == Some(info.site_key.as_str());
        let window_weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(window) = window_weak.upgrade() else { return };
            let choice =
                crate::dialogs::ask_unsent_changes_dialog(&window, std::slice::from_ref(&info.filename), can_upload)
                    .await;
            let edits = window.imp().edit_sessions.get().unwrap();
            match choice {
                UnsentChoice::Cancel => {}
                UnsentChoice::Discard => edits.close(id),
                UnsentChoice::Upload => edits.close_after_upload(id),
            }
        });
    }

    pub(crate) fn enqueue_items(
        &self,
        items: Vec<(String, bool)>,
        local_dir: std::path::PathBuf,
        remote_dir: String,
        direction: TransferDirection,
    ) {
        let window_weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Some(window) = window_weak.upgrade() else {
                return;
            };
            let Some(conn) = window.get_connection() else {
                return;
            };
            let imp = window.imp();

            let selection: Vec<Selection> = items
                .into_iter()
                .map(|(name, is_dir)| Selection { name, is_dir })
                .collect();
            let core_direction = match direction {
                TransferDirection::Upload => Direction::Upload,
                TransferDirection::Download => Direction::Download,
            };
            let requests =
                expand(&conn, &selection, &local_dir, &remote_dir, core_direction).await;
            // Expansion awaits the server; skip if the user switched or
            // closed the connection meanwhile.
            if !requests.is_empty() && imp.transfer_queue.get().unwrap().enqueue(&conn, requests) {
                imp.transfer_revealer.set_reveal_child(true);
            }
        });
    }

    /// Reload the panel a finished transfer wrote into.
    pub(crate) fn reload_after_transfer(&self, direction: u32) {
        if direction == DIRECTION_UPLOAD {
            self.imp().right_panel.reload();
        } else {
            self.imp().left_panel.reload();
        }
    }

    pub(crate) fn on_upload_clicked(&self) {
        if self.get_connection().is_none() {
            return;
        }

        let imp = self.imp();
        let selected = imp.left_panel.selected_items();
        if selected.is_empty() {
            let toast = adw::Toast::new(&gettext("No files selected for upload"));
            imp.toast_overlay.add_toast(toast);
            return;
        }

        let items: Vec<(String, bool)> = selected
            .iter()
            .map(|i| (i.name(), i.is_dir()))
            .collect();

        self.enqueue_items(
            items,
            imp.left_panel.current_path(),
            imp.right_panel.remote_path(),
            TransferDirection::Upload,
        );
    }

    pub(crate) fn on_download_clicked(&self) {
        if self.get_connection().is_none() {
            return;
        }

        let imp = self.imp();
        let selected = imp.right_panel.selected_items();
        if selected.is_empty() {
            let toast = adw::Toast::new(&gettext("No files selected for download"));
            imp.toast_overlay.add_toast(toast);
            return;
        }

        let items: Vec<(String, bool)> = selected
            .iter()
            .map(|i| (i.name(), i.is_dir()))
            .collect();

        self.enqueue_items(
            items,
            imp.left_panel.current_path(),
            imp.right_panel.remote_path(),
            TransferDirection::Download,
        );
    }

    pub(crate) fn setup_double_click_transfer(&self) {
        let imp = self.imp();

        // Left panel: double-click file → upload
        imp.left_panel.connect_closure(
            "file-activated",
            false,
            glib::closure_local!(
                #[weak(rename_to = window)]
                self,
                move |_panel: crate::file_panel::FilePanel, filename: String| {
                    if window.get_connection().is_none() {
                        let toast =
                            adw::Toast::new(&gettext("Not connected to a server"));
                        window.imp().toast_overlay.add_toast(toast);
                        return;
                    }
                    let imp = window.imp();
                    window.enqueue_items(
                        vec![(filename, false)],
                        imp.left_panel.current_path(),
                        imp.right_panel.remote_path(),
                        TransferDirection::Upload,
                    );
                }
            ),
        );

        // Right panel: double-click file → download
        imp.right_panel.connect_closure(
            "file-activated",
            false,
            glib::closure_local!(
                #[weak(rename_to = window)]
                self,
                move |_panel: crate::file_panel::FilePanel, filename: String| {
                    if window.get_connection().is_none() {
                        return;
                    }
                    let imp = window.imp();
                    window.enqueue_items(
                        vec![(filename, false)],
                        imp.left_panel.current_path(),
                        imp.right_panel.remote_path(),
                        TransferDirection::Download,
                    );
                }
            ),
        );
    }
}

/// The buttons at the end of a queue row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Pause,
    Resume,
    Cancel,
    Retry,
    Remove,
}

impl RowAction {
    const ALL: [RowAction; 5] = [Self::Pause, Self::Resume, Self::Cancel, Self::Retry, Self::Remove];

    fn icon_name(self) -> &'static str {
        match self {
            Self::Pause => "media-playback-pause-symbolic",
            Self::Resume => "media-playback-start-symbolic",
            Self::Cancel => "process-stop-symbolic",
            Self::Retry => "view-refresh-symbolic",
            Self::Remove => "edit-clear-symbolic",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Pause => gettext("Pause"),
            Self::Resume => gettext("Resume"),
            Self::Cancel => gettext("Cancel"),
            Self::Retry => gettext("Retry"),
            Self::Remove => gettext("Remove"),
        }
    }

    /// Whether the button is offered for a row with `status`.
    fn applies_to(self, status: u32) -> bool {
        match self {
            Self::Pause => matches!(status, STATUS_QUEUED | STATUS_ACTIVE),
            Self::Resume => status == STATUS_PAUSED,
            Self::Cancel => matches!(status, STATUS_QUEUED | STATUS_ACTIVE | STATUS_PAUSED),
            Self::Retry => matches!(status, STATUS_FAILED | STATUS_CANCELLED),
            Self::Remove => {
                matches!(status, STATUS_FAILED | STATUS_CANCELLED | STATUS_COMPLETED | STATUS_SKIPPED)
            }
        }
    }
}

/// Widgets of one queue row.
#[derive(Clone)]
struct TransferRow {
    container: gtk::Box,
    icon: gtk::Image,
    filename: gtk::Label,
    progress: gtk::ProgressBar,
    status: gtk::Label,
    buttons: Vec<(RowAction, gtk::Button)>,
}

impl TransferRow {
    fn new() -> Self {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        container.set_margin_start(8);
        container.set_margin_end(8);
        container.set_margin_top(4);
        container.set_margin_bottom(4);

        let icon = gtk::Image::new();
        container.append(&icon);

        let filename = gtk::Label::new(None);
        filename.set_xalign(0.0);
        filename.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        filename.set_width_chars(20);
        container.append(&filename);

        let progress = gtk::ProgressBar::new();
        progress.set_hexpand(true);
        progress.set_valign(gtk::Align::Center);
        container.append(&progress);

        let status = gtk::Label::new(None);
        status.set_width_chars(25);
        status.set_xalign(1.0);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        status.add_css_class("caption");
        status.add_css_class("dimmed");
        container.append(&status);

        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        button_box.set_valign(gtk::Align::Center);
        let buttons = RowAction::ALL
            .into_iter()
            .map(|action| {
                let label = action.label();
                let button = gtk::Button::from_icon_name(action.icon_name());
                button.set_tooltip_text(Some(&label));
                button.update_property(&[gtk::accessible::Property::Label(&label)]);
                button.add_css_class("flat");
                button.add_css_class("circular");
                button.set_visible(false);
                button_box.append(&button);
                (action, button)
            })
            .collect();
        container.append(&button_box);

        Self { container, icon, filename, progress, status, buttons }
    }

    fn button(&self, action: RowAction) -> &gtk::Button {
        &self.buttons.iter().find(|(a, _)| *a == action).unwrap().1
    }

    fn update(&self, item: &TransferItem) {
        let status = item.status();
        self.progress.set_fraction(item.progress());
        self.status.set_label(&item.status_label());
        // Sizes stay available while the label shows speed and time.
        let tooltip = match status {
            STATUS_ACTIVE | STATUS_PAUSED => Some(item.size_label()),
            // Error messages may be cut off in the row.
            STATUS_FAILED | STATUS_CANCELLED => Some(item.status_label()),
            _ => None,
        };
        self.status.set_tooltip_text(tooltip.as_deref());
        for (action, button) in &self.buttons {
            let offered = action.applies_to(status) && !(item.detached() && action == &RowAction::Pause);
            button.set_visible(offered);
        }
    }
}
