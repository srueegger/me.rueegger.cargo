// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use gettextrs::gettext;
use gtk::{gio, gdk, glib, prelude::*, subclass::prelude::*};
use libadwaita as adw;
use adw::prelude::*;
use adw::subclass::prelude::*;

use crate::config::{APP_ID, VERSION};
use crate::window::CargoWindow;

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub struct CargoApplication {}

    #[glib::object_subclass]
    impl ObjectSubclass for CargoApplication {
        const NAME: &'static str = "CargoApplication";
        type Type = super::CargoApplication;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for CargoApplication {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.setup_gactions();
        }
    }

    impl ApplicationImpl for CargoApplication {
        fn startup(&self) {
            self.parent_startup();

            let display = gdk::Display::default().unwrap();

            let provider = gtk::CssProvider::new();
            provider.load_from_resource("/me/rueegger/cargo/style.css");
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );

            // Register app-bundled icons (protocol icons etc.)
            let icon_theme = gtk::IconTheme::for_display(&display);
            icon_theme.add_resource_path("/me/rueegger/cargo/icons");
        }

        fn activate(&self) {
            let app = self.obj();
            let window = if let Some(window) = app.active_window() {
                window
            } else {
                let window = CargoWindow::new(app.upcast_ref::<adw::Application>());
                window.upcast()
            };
            window.present();
        }
    }

    impl GtkApplicationImpl for CargoApplication {}
    impl AdwApplicationImpl for CargoApplication {}
}

glib::wrapper! {
    pub struct CargoApplication(ObjectSubclass<imp::CargoApplication>)
        @extends gio::Application, gtk::Application, adw::Application,
        @implements gio::ActionGroup, gio::ActionMap;
}

impl CargoApplication {
    pub fn new() -> Self {
        glib::Object::builder()
            .property("application-id", APP_ID)
            .property("flags", gio::ApplicationFlags::FLAGS_NONE)
            .build()
    }

    fn setup_gactions(&self) {
        // Closing the windows asks first while transfers are running; the
        // application ends with the last window once nothing holds it.
        let quit_action = gio::ActionEntry::builder("quit")
            .activate(move |app: &Self, _, _| {
                let windows = app.windows();
                if windows.is_empty() {
                    app.quit();
                }
                for window in windows {
                    window.close();
                }
            })
            .build();
        let about_action = gio::ActionEntry::builder("about")
            .activate(move |app: &Self, _, _| app.show_about())
            .build();
        self.add_action_entries([quit_action, about_action]);

        self.set_accels_for_action("app.quit", &["<primary>q"]);
        self.set_accels_for_action("win.site-manager", &["<primary>s"]);
        self.set_accels_for_action("win.refresh", &["F5"]);
        self.set_accels_for_action("win.toggle-hidden", &["<primary>h"]);
        self.set_accels_for_action("win.toggle-sidebar", &["F9"]);
        self.set_accels_for_action("win.upload", &["<primary>u"]);
        self.set_accels_for_action("win.download", &["<primary>d"]);
        self.set_accels_for_action("win.new-folder", &["<primary><shift>n"]);
        self.set_accels_for_action("win.show-shortcuts", &["<primary>question"]);
    }

    fn show_about(&self) {
        let window = self.active_window().unwrap();

        // Name, version, developer, license, links and the release notes of
        // the current version come from the metainfo file, so they are
        // maintained in one place. Cargo.toml carries MAJOR.MINOR.0, the
        // metainfo the GNOME-style MAJOR.MINOR shown here.
        let version = VERSION.strip_suffix(".0").unwrap_or(VERSION);
        let about = adw::AboutDialog::from_appdata(
            "/me/rueegger/cargo/me.rueegger.cargo.metainfo.xml",
            Some(version),
        );
        about.set_developers(&["Samuel Rüegger"]);
        about.set_copyright("© 2026 Samuel Rüegger");
        about.set_translator_credits(&gettext("translator-credits"));

        about.add_credit_section(
            Some(&gettext("Libraries")),
            &[
                "GTK 4 https://gtk.org",
                "Libadwaita https://gnome.pages.gitlab.gnome.org/libadwaita",
                "russh https://github.com/Eugeny/russh",
                "suppaftp https://github.com/veeso/suppaftp",
                "Tokio https://tokio.rs",
            ],
        );

        about.present(Some(&window));
    }
}
