use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use libadwaita as adw;
use adw::prelude::*;

use gettextrs::gettext;

use crate::keyring;
use crate::site_manager::{AuthMethodType, SiteStore};

use super::CargoWindow;

impl CargoWindow {
    pub(crate) fn setup_sidebar(&self) {
        // Add breakpoint: collapse sidebar when window width < 650px
        let breakpoint = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            650.0,
            adw::LengthUnit::Px,
        ));
        breakpoint.add_setter(&*self.imp().split_view, "collapsed", Some(&true.to_value()));
        self.add_breakpoint(breakpoint);

        // Sidebar button + separator only visible when collapsed (narrow window)
        let collapsed = self.imp().split_view.is_collapsed();
        self.imp().sidebar_button.set_visible(collapsed);
        self.imp().sidebar_separator.set_visible(collapsed);

        // Toggle button controls overlay sidebar when collapsed
        self.imp()
            .sidebar_button
            .bind_property("active", &*self.imp().split_view, "show-sidebar")
            .bidirectional()
            .sync_create()
            .build();

        // When collapsed state changes, show/hide the toggle button
        // and auto-hide the sidebar overlay
        self.imp().split_view.connect_collapsed_notify(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |split_view| {
                let collapsed = split_view.is_collapsed();
                window.imp().sidebar_button.set_visible(collapsed);
                window.imp().sidebar_separator.set_visible(collapsed);
                if collapsed {
                    split_view.set_show_sidebar(false);
                }
            }
        ));

        // New Site button → open Site Manager
        self.imp().new_site_button.connect_clicked(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_| {
                window.open_site_manager();
            }
        ));

        // Populate sidebar with saved sites
        self.populate_sidebar();

        // Item activation → connect or disconnect
        self.imp().sidebar.connect_activated(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, index| {
                let Some(site_id) = window.sidebar_site_id(index) else {
                    return;
                };
                let connected_id = window.imp().connected_site_id.borrow().clone();
                if connected_id.as_deref() == Some(site_id.as_str()) {
                    // Already connected → disconnect
                    window.disconnect();
                } else {
                    window.initiate_sidebar_connect(&site_id);
                }
            }
        ));
    }

    /// Site ID of the sidebar item at `index`.
    fn sidebar_site_id(&self, index: u32) -> Option<String> {
        self.imp()
            .sidebar_site_ids
            .borrow()
            .get(index as usize)
            .cloned()
    }

    pub(crate) fn populate_sidebar(&self) {
        let sidebar = &*self.imp().sidebar;
        sidebar.remove_all();

        let store = SiteStore::load();
        let connected_id = self.imp().connected_site_id.borrow().clone();

        let section = adw::SidebarSection::new();
        let mut site_ids = Vec::with_capacity(store.sites.len());
        let mut connected_index = gtk::INVALID_LIST_POSITION;

        for site in &store.sites {
            let icon_name = match site.protocol {
                crate::site_manager::SerializableProtocol::Ftp => "cargo-ftp-symbolic",
                crate::site_manager::SerializableProtocol::Ftps => "cargo-ftps-symbolic",
                crate::site_manager::SerializableProtocol::Sftp => "cargo-sftp-symbolic",
            };
            let item = adw::SidebarItem::builder()
                .title(site.name.as_str())
                .icon_name(icon_name)
                .tooltip(format!("{}@{}", site.username, site.host))
                .build();

            if connected_id.as_deref() == Some(&site.id) {
                let dot = gtk::Label::new(Some("\u{25CF}"));
                dot.add_css_class("success");
                dot.set_tooltip_text(Some(&gettext("Connected")));
                item.set_suffix(Some(&dot));
                connected_index = site_ids.len() as u32;
            }

            section.append(item);
            site_ids.push(site.id.clone());
        }

        self.imp().sidebar_site_ids.replace(site_ids);
        if section.items().n_items() > 0 {
            sidebar.append(section);
        }
        // AdwSidebar always keeps the last clicked item selected; mirror the
        // active connection instead (none when disconnected).
        sidebar.set_selected(connected_index);
    }

    pub(crate) fn setup_sidebar_context_menu(&self) {
        // Actions
        let disconnect_action = gio::SimpleAction::new("sidebar-disconnect", None);
        disconnect_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                window.disconnect();
            }
        ));

        let edit_action = gio::SimpleAction::new("sidebar-edit", None);
        edit_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                let site_id = window.imp().sidebar_context_site_id.borrow().clone();
                if let Some(id) = site_id {
                    let dialog =
                        crate::dialogs::site_manager::CargoSiteManagerDialog::new();
                    dialog.select_site_by_id(&id);
                    dialog.connect_closed(glib::clone!(
                        #[weak]
                        window,
                        move |dialog| {
                            window.populate_sidebar();
                            if let Some((profile, password)) =
                                dialog.take_connect_request()
                            {
                                window.initiate_connection(profile, password);
                            }
                        }
                    ));
                    dialog.present(Some(&window));
                }
            }
        ));

        let delete_action = gio::SimpleAction::new("sidebar-delete", None);
        delete_action.connect_activate(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, _| {
                let site_id = window.imp().sidebar_context_site_id.borrow().clone();
                if let Some(id) = site_id {
                    let store = SiteStore::load();
                    let name = store
                        .find(&id)
                        .map(|s| s.name.clone())
                        .unwrap_or_default();

                    let dialog = adw::AlertDialog::builder()
                        .heading(gettext("Delete Connection"))
                        .body(
                            gettext("Are you sure you want to delete '%s'?")
                                .replace("%s", &name),
                        )
                        .build();
                    dialog.add_response("cancel", &gettext("Cancel"));
                    dialog.add_response("delete", &gettext("Delete"));
                    dialog.set_response_appearance(
                        "delete",
                        adw::ResponseAppearance::Destructive,
                    );
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");

                    let window_weak = window.downgrade();
                    let id_clone = id.clone();
                    dialog.connect_response(None, move |_dialog, response| {
                        if response == "delete" {
                            let Some(window) = window_weak.upgrade() else {
                                return;
                            };
                            keyring::clear_password(&id_clone);
                            let mut store = SiteStore::load();
                            store.remove(&id_clone);
                            if let Err(e) = store.save() {
                                log::error!("Failed to save sites: {}", e);
                            }
                            window.populate_sidebar();
                        }
                    });

                    dialog.present(Some(&window));
                }
            }
        ));

        self.add_action(&disconnect_action);
        self.add_action(&edit_action);
        self.add_action(&delete_action);

        // Menu model
        let menu = gio::Menu::new();
        let conn_section = gio::Menu::new();
        conn_section.append(
            Some(&gettext("Disconnect")),
            Some("win.sidebar-disconnect"),
        );
        menu.append_section(None, &conn_section);

        let edit_section = gio::Menu::new();
        edit_section.append(Some(&gettext("Edit")), Some("win.sidebar-edit"));
        edit_section.append(Some(&gettext("Delete")), Some("win.sidebar-delete"));
        menu.append_section(None, &edit_section);

        // AdwSidebar shows the menu on right click / long press itself
        self.imp().sidebar.set_menu_model(Some(&menu));
        self.imp().sidebar.connect_setup_menu(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, item| {
                // Called with None when the menu closes
                let Some(item) = item else {
                    return;
                };
                let Some(site_id) = window.sidebar_site_id(item.index()) else {
                    return;
                };
                let connected_id = window.imp().connected_site_id.borrow().clone();
                let is_connected = connected_id.as_deref() == Some(site_id.as_str());

                *window.imp().sidebar_context_site_id.borrow_mut() = Some(site_id);

                // Disconnect only for the active connection, Edit and Delete
                // only for the others
                for (name, enabled) in [
                    ("sidebar-disconnect", is_connected),
                    ("sidebar-edit", !is_connected),
                    ("sidebar-delete", !is_connected),
                ] {
                    if let Some(action) = window
                        .lookup_action(name)
                        .and_downcast::<gio::SimpleAction>()
                    {
                        action.set_enabled(enabled);
                    }
                }
            }
        ));
    }

    pub(crate) fn initiate_sidebar_connect(&self, site_id: &str) {
        let store = SiteStore::load();
        let Some(profile) = store.find(site_id) else {
            return;
        };
        let profile = profile.clone();

        match &profile.auth_method {
            AuthMethodType::Agent => {
                self.initiate_connection(profile, None);
            }
            AuthMethodType::Password | AuthMethodType::KeyFile { .. } => {
                // Try loading password from keyring first
                let stored_pw = keyring::lookup_password(&profile.id);
                if stored_pw.is_some() {
                    self.initiate_connection(profile, stored_pw);
                    return;
                }

                let heading = gettext("Connect to %s").replace("%s", &profile.name);
                let body = match &profile.auth_method {
                    AuthMethodType::KeyFile { .. } => gettext("Enter passphrase for key"),
                    _ => gettext("Enter password"),
                };

                let dialog = adw::AlertDialog::builder()
                    .heading(heading)
                    .body(body)
                    .build();

                let entry = gtk::PasswordEntry::builder()
                    .show_peek_icon(true)
                    .build();
                entry.set_margin_start(12);
                entry.set_margin_end(12);
                dialog.set_extra_child(Some(&entry));

                dialog.add_response("cancel", &gettext("Cancel"));
                dialog.add_response("connect", &gettext("Connect"));
                dialog.set_response_appearance(
                    "connect",
                    adw::ResponseAppearance::Suggested,
                );
                dialog.set_default_response(Some("connect"));
                dialog.set_close_response("cancel");

                let window_weak = self.downgrade();
                let entry_clone = entry.clone();
                dialog.connect_response(None, move |_dialog, response| {
                    if response == "connect" {
                        let Some(window) = window_weak.upgrade() else {
                            return;
                        };
                        let password = entry_clone.text().to_string();
                        let pw = if password.is_empty() {
                            None
                        } else {
                            Some(password)
                        };
                        window.initiate_connection(profile.clone(), pw);
                    }
                });

                dialog.present(Some(self));
            }
        }
    }
}
