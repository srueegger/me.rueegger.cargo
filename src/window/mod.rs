// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

mod sidebar;
mod connection;
mod transfers;
mod file_operations;
mod drag_drop;
mod context_menus;
mod sync_nav;
mod progress_indicator;

use std::rc::Rc;

use gtk::{gio, glib, prelude::*, subclass::prelude::*, CompositeTemplate};
use libadwaita as adw;
use adw::prelude::*;
use adw::subclass::prelude::*;

use gettextrs::gettext;

use crate::config::APP_ID;
use crate::transfer::item::TransferItem;
use crate::edit::GtkEditSessions;
use crate::transfer::queue::GtkTransferQueue;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct DndPayload {
    pub source: String,
    pub items: Vec<(String, bool)>, // (name, is_dir)
}

pub(crate) enum TransferDirection {
    Upload,
    Download,
}

mod imp {
    use super::*;
    use std::cell::{Cell, OnceCell, RefCell};

    #[derive(CompositeTemplate, Default)]
    #[template(resource = "/me/rueegger/cargo/ui/window.ui")]
    pub struct CargoWindow {
        #[template_child]
        pub header_bar: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub paned: TemplateChild<gtk::Paned>,
        #[template_child]
        pub left_panel: TemplateChild<crate::file_panel::FilePanel>,
        #[template_child]
        pub right_panel: TemplateChild<crate::file_panel::FilePanel>,
        #[template_child]
        pub hidden_files_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub new_site_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub upload_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub download_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub transfer_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub transfer_list_view: TemplateChild<gtk::ListView>,
        #[template_child]
        pub edited_files_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub edited_files_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub clear_transfers_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub pause_all_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub sync_nav_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub refresh_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub split_view: TemplateChild<adw::OverlaySplitView>,
        #[template_child]
        pub sidebar_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub sidebar: TemplateChild<adw::Sidebar>,
        #[template_child]
        pub sidebar_separator: TemplateChild<gtk::Separator>,
        #[template_child]
        pub progress_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub progress_box: TemplateChild<gtk::Box>,

        pub transfer_queue: OnceCell<Rc<GtkTransferQueue>>,
        pub edit_sessions: OnceCell<Rc<GtkEditSessions>>,
        pub syncing: Cell<bool>,
        pub connected_site_id: RefCell<Option<String>>,
        pub left_context_menu: RefCell<Option<gtk::PopoverMenu>>,
        pub right_context_menu: RefCell<Option<gtk::PopoverMenu>>,
        /// Site IDs in the order of the sidebar items (index = item index)
        pub sidebar_site_ids: RefCell<Vec<String>>,
        pub sidebar_context_site_id: RefCell<Option<String>>,
        /// The user confirmed closing although transfers were running.
        pub close_confirmed: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CargoWindow {
        const NAME: &'static str = "CargoWindow";
        type Type = super::CargoWindow;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            crate::file_item::FileItem::ensure_type();
            crate::file_panel::FilePanel::ensure_type();
            crate::dialogs::site_manager::CargoSiteManagerDialog::ensure_type();
            TransferItem::ensure_type();
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for CargoWindow {
        fn dispose(&self) {
            if let Some(popover) = self.left_context_menu.take() {
                popover.unparent();
            }
            if let Some(popover) = self.right_context_menu.take() {
                popover.unparent();
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            self.transfer_queue
                .set(GtkTransferQueue::new(&obj))
                .unwrap();
            self.edit_sessions
                .set(GtkEditSessions::new(&obj))
                .unwrap();
            obj.load_window_state();
            obj.setup_hidden_files_toggle();
            obj.setup_sidebar();
            obj.setup_sidebar_context_menu();
            obj.setup_site_manager_action();
            obj.setup_transfer_buttons();
            obj.setup_transfer_queue_ui();
            obj.setup_edited_files_ui();
            obj.setup_double_click_transfer();
            obj.setup_sync_navigation();
            obj.setup_refresh_button();
            obj.setup_drag_and_drop();
            obj.setup_context_menus();
            obj.setup_connection_error_handler();
            obj.setup_progress_indicator();
        }
    }

    impl WidgetImpl for CargoWindow {}
    impl WindowImpl for CargoWindow {
        fn close_request(&self) -> glib::Propagation {
            let obj = self.obj();
            let queue = self.transfer_queue.get().unwrap();
            let edits = self.edit_sessions.get().unwrap();
            if !self.close_confirmed.get() && (queue.is_running() || !edits.unsent().is_empty()) {
                obj.confirm_close();
                return glib::Propagation::Stop;
            }
            obj.save_window_state();
            // Nothing is uploaded any more; the local copies go.
            edits.discard_all();
            // Paused, failed and cancelled transfers go, as on a disconnect.
            queue.discard_inactive();
            if self.right_panel.is_remote() {
                queue.detach();
                self.right_panel.set_local_mode();
            }
            glib::Propagation::Proceed
        }
    }
    impl ApplicationWindowImpl for CargoWindow {}
    impl AdwApplicationWindowImpl for CargoWindow {}
}

glib::wrapper! {
    pub struct CargoWindow(ObjectSubclass<imp::CargoWindow>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow,
                 gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap,
                    gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native,
                    gtk::Root, gtk::ShortcutManager;
}

impl CargoWindow {
    pub fn new(app: &adw::Application) -> Self {
        glib::Object::builder()
            .property("application", app)
            .build()
    }

    fn settings(&self) -> gio::Settings {
        gio::Settings::new(APP_ID)
    }

    fn save_window_state(&self) {
        let settings = self.settings();
        let (width, height) = self.default_size();
        settings.set_int("window-width", width).unwrap();
        settings.set_int("window-height", height).unwrap();
        settings
            .set_boolean("is-maximized", self.is_maximized())
            .unwrap();
    }

    fn load_window_state(&self) {
        let settings = self.settings();
        let width = settings.int("window-width");
        let height = settings.int("window-height");
        let is_maximized = settings.boolean("is-maximized");

        self.set_default_size(width, height);
        if is_maximized {
            self.maximize();
        }
    }

    fn setup_hidden_files_toggle(&self) {
        let settings = self.settings();
        settings
            .bind("show-hidden-files", &*self.imp().hidden_files_button, "active")
            .build();
    }

    pub(crate) fn set_transfer_buttons_sensitive(&self, sensitive: bool) {
        self.imp().upload_button.set_sensitive(sensitive);
        self.imp().download_button.set_sensitive(sensitive);
        self.imp().sync_nav_button.set_sensitive(sensitive);
        self.set_action_enabled("new-folder-remote", sensitive);
    }

    fn open_site_manager(&self) {
        let dialog = crate::dialogs::site_manager::CargoSiteManagerDialog::new();
        dialog.connect_closed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |dialog| {
                // Refresh sidebar (sites may have been added/removed/edited)
                window.populate_sidebar();
                if let Some((profile, password)) = dialog.take_connect_request() {
                    window.initiate_connection(profile, password);
                }
            }
        ));
        dialog.present(Some(self));
    }

    fn setup_site_manager_action(&self) {
        // Menu action + keyboard shortcut (Ctrl+S)
        let sm_action = gio::SimpleAction::new("site-manager", None);
        sm_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.open_site_manager();
            }
        ));
        self.add_action(&sm_action);

        // Refresh (F5)
        let refresh_action = gio::SimpleAction::new("refresh", None);
        refresh_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.imp().left_panel.reload();
                window.imp().right_panel.reload();
            }
        ));
        self.add_action(&refresh_action);

        // Toggle hidden files (Ctrl+H)
        let hidden_action = gio::SimpleAction::new("toggle-hidden", None);
        hidden_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                let btn = &window.imp().hidden_files_button;
                btn.set_active(!btn.is_active());
            }
        ));
        self.add_action(&hidden_action);

        // Toggle sidebar (F9)
        let sidebar_action = gio::SimpleAction::new("toggle-sidebar", None);
        sidebar_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                let btn = &window.imp().sidebar_button;
                btn.set_active(!btn.is_active());
            }
        ));
        self.add_action(&sidebar_action);

        // Upload selected (Ctrl+U)
        let upload_action = gio::SimpleAction::new("upload", None);
        upload_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_upload_clicked();
            }
        ));
        self.add_action(&upload_action);

        // Download selected (Ctrl+D)
        let download_action = gio::SimpleAction::new("download", None);
        download_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_download_clicked();
            }
        ));
        self.add_action(&download_action);

        // Show shortcuts (Ctrl+?)
        let shortcuts_action = gio::SimpleAction::new("show-shortcuts", None);
        shortcuts_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.show_shortcuts();
            }
        ));
        self.add_action(&shortcuts_action);
    }

    /// Ask before closing while transfers are running (closing cancels
    /// them; paused ones do not count) or edited files have changes that
    /// were not uploaded (closing discards them).
    fn confirm_close(&self) {
        let running = self.imp().transfer_queue.get().unwrap().is_running();
        let names: Vec<String> = self
            .imp()
            .edit_sessions
            .get()
            .unwrap()
            .unsent()
            .into_iter()
            .map(|info| info.filename)
            .collect();
        let mut body = Vec::new();
        if running {
            body.push(gettext("The running transfers will be cancelled."));
        }
        if !names.is_empty() {
            body.push(crate::dialogs::unsent_quit_note(&names));
        }
        let heading = if running { gettext("Transfers Still Running") } else { gettext("Changes Not Uploaded") };
        let dialog = adw::AlertDialog::builder()
            .heading(heading)
            .body(body.join("\n\n"))
            .build();
        dialog.add_response("cancel", &gettext("Cancel"));
        let quit_label = if names.is_empty() { gettext("Quit") } else { gettext("Discard and Quit") };
        dialog.add_response("quit", &quit_label);
        dialog.set_response_appearance("quit", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.connect_response(
            Some("quit"),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |_, _| {
                    // Paused transfers go and keep their partial files.
                    // The application stays until the cancelled transfers
                    // have stopped and cleaned up (its hold), then ends.
                    // The edited files' copies go in close_request.
                    window.imp().transfer_queue.get().unwrap().quit();
                    window.imp().close_confirmed.set(true);
                    window.close();
                }
            ),
        );
        dialog.present(Some(self));
    }

    pub(crate) fn show_toast(&self, text: &str) {
        self.imp().toast_overlay.add_toast(adw::Toast::new(text));
    }

    pub(crate) fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    fn show_shortcuts(&self) {
        let builder = gtk::Builder::from_resource("/me/rueegger/cargo/ui/shortcuts.ui");
        let dialog = builder
            .object::<adw::ShortcutsDialog>("shortcuts_dialog")
            .unwrap();
        dialog.present(Some(self));
    }
}
