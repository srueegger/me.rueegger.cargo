use gtk::{gdk, gio, glib, prelude::*, subclass::prelude::*};

use gettextrs::gettext;

use super::CargoWindow;

impl CargoWindow {
    pub(crate) fn setup_context_menus(&self) {
        // Actions
        let upload_action = gio::SimpleAction::new("upload-selected", None);
        upload_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_upload_clicked();
            }
        ));

        let download_action = gio::SimpleAction::new("download-selected", None);
        download_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_download_clicked();
            }
        ));

        let edit_remote_action = gio::SimpleAction::new("edit-remote", None);
        edit_remote_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_edit_remote();
            }
        ));

        let rename_local_action = gio::SimpleAction::new("rename-local", None);
        rename_local_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_rename_local();
            }
        ));

        let rename_remote_action = gio::SimpleAction::new("rename-remote", None);
        rename_remote_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_rename_remote();
            }
        ));

        let delete_local_action = gio::SimpleAction::new("delete-local", None);
        delete_local_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_delete_local();
            }
        ));

        let delete_remote_action = gio::SimpleAction::new("delete-remote", None);
        delete_remote_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_delete_remote();
            }
        ));

        let chmod_remote_action = gio::SimpleAction::new("chmod-remote", None);
        chmod_remote_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_chmod_remote();
            }
        ));

        let new_folder_local_action = gio::SimpleAction::new("new-folder-local", None);
        new_folder_local_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_new_folder_local();
            }
        ));

        let new_folder_remote_action = gio::SimpleAction::new("new-folder-remote", None);
        new_folder_remote_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_new_folder_remote();
            }
        ));
        // Enabled once the right list is connected
        new_folder_remote_action.set_enabled(false);

        // Keyboard shortcut: the list that has the focus
        let new_folder_action = gio::SimpleAction::new("new-folder", None);
        new_folder_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.on_new_folder_focused();
            }
        ));

        self.add_action(&new_folder_local_action);
        self.add_action(&new_folder_remote_action);
        self.add_action(&new_folder_action);
        self.add_action(&upload_action);
        self.add_action(&download_action);
        self.add_action(&edit_remote_action);
        self.add_action(&rename_local_action);
        self.add_action(&rename_remote_action);
        self.add_action(&delete_local_action);
        self.add_action(&delete_remote_action);
        self.add_action(&chmod_remote_action);

        // Left panel: Upload | Rename + Delete
        let left_menu = gio::Menu::new();
        left_menu.append(Some(&gettext("Upload")), Some("win.upload-selected"));
        let left_section = gio::Menu::new();
        left_section.append(Some(&gettext("Rename")), Some("win.rename-local"));
        left_section.append(Some(&gettext("Delete")), Some("win.delete-local"));
        left_menu.append_section(None, &left_section);
        let left_new_section = gio::Menu::new();
        left_new_section.append(Some(&gettext("New Folder")), Some("win.new-folder-local"));
        left_menu.append_section(None, &left_new_section);
        let left_popover = gtk::PopoverMenu::from_model(Some(&left_menu));
        left_popover.set_parent(self.imp().left_panel.column_view().upcast_ref::<gtk::Widget>());
        left_popover.set_has_arrow(false);

        let left_gesture = gtk::GestureClick::new();
        left_gesture.set_button(3);
        left_gesture.connect_pressed(glib::clone!(
            #[weak]
            left_popover,
            #[weak(rename_to = panel)]
            self.imp().left_panel,
            #[weak(rename_to = window)]
            self,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                panel.select_at_coords(x, y);
                // Entries that act on the selection need one (Rename: exactly one)
                let count = panel.selected_items().len();
                window.set_action_enabled("rename-local", count == 1);
                window.set_action_enabled("upload-selected", count >= 1);
                window.set_action_enabled("delete-local", count >= 1);
                left_popover.set_pointing_to(Some(&gdk::Rectangle::new(
                    x as i32, y as i32, 1, 1,
                )));
                left_popover.popup();
            }
        ));
        self.imp().left_panel.column_view().add_controller(left_gesture);
        self.imp().left_context_menu.replace(Some(left_popover));

        // Right panel: Download, Edit | Rename + Delete
        let right_menu = gio::Menu::new();
        right_menu.append(Some(&gettext("Download")), Some("win.download-selected"));
        right_menu.append(Some(&gettext("Edit")), Some("win.edit-remote"));
        let right_section = gio::Menu::new();
        right_section.append(Some(&gettext("Rename")), Some("win.rename-remote"));
        right_section.append(Some(&gettext("Delete")), Some("win.delete-remote"));
        right_menu.append_section(None, &right_section);
        let right_new_section = gio::Menu::new();
        right_new_section.append(Some(&gettext("New Folder")), Some("win.new-folder-remote"));
        right_menu.append_section(None, &right_new_section);
        let perm_section = gio::Menu::new();
        perm_section.append(Some(&gettext("Permissions")), Some("win.chmod-remote"));
        right_menu.append_section(None, &perm_section);
        let right_popover = gtk::PopoverMenu::from_model(Some(&right_menu));
        right_popover.set_parent(self.imp().right_panel.column_view().upcast_ref::<gtk::Widget>());
        right_popover.set_has_arrow(false);

        let right_gesture = gtk::GestureClick::new();
        right_gesture.set_button(3);
        right_gesture.connect_pressed(glib::clone!(
            #[weak]
            right_popover,
            #[weak(rename_to = panel)]
            self.imp().right_panel,
            #[weak(rename_to = window)]
            self,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                panel.select_at_coords(x, y);
                // Entries that act on the selection need one (Rename and
                // Permissions: exactly one)
                let count = panel.selected_items().len();
                window.set_action_enabled("rename-remote", count == 1);
                window.set_action_enabled("chmod-remote", count == 1);
                window.set_action_enabled("download-selected", count >= 1);
                window.set_action_enabled("delete-remote", count >= 1);
                // Edit: exactly one file, no folder
                let one_file = matches!(panel.selected_items().as_slice(), [item] if !item.is_dir());
                window.set_action_enabled("edit-remote", one_file && window.get_connection().is_some());
                right_popover.set_pointing_to(Some(&gdk::Rectangle::new(
                    x as i32, y as i32, 1, 1,
                )));
                right_popover.popup();
            }
        ));
        self.imp().right_panel.column_view().add_controller(right_gesture);
        self.imp().right_context_menu.replace(Some(right_popover));
    }

    pub(crate) fn set_action_enabled(&self, name: &str, enabled: bool) {
        if let Some(action) = self.lookup_action(name) {
            if let Some(action) = action.downcast_ref::<gio::SimpleAction>() {
                action.set_enabled(enabled);
            }
        }
    }
}
