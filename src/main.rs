// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

mod application;
mod config;
mod dialogs;
mod edit;
mod file_item;
mod file_panel;
mod keyring;
mod transfer;
mod window;

use gettextrs::LocaleCategory;
use gtk::{gio, glib, prelude::*};

use self::application::CargoApplication;
use self::config::{GETTEXT_PACKAGE, LOCALEDIR, PKGDATADIR};

fn main() -> glib::ExitCode {
    // Set up gettext translations.
    // SAFETY: called first thing in main, before any other thread exists that
    // could read or modify the locale concurrently.
    unsafe {
        gettextrs::setlocale(LocaleCategory::LcAll, "");
    }

    // One translation directory: CARGO_LOCALEDIR if set (the FlatPark
    // package runs the binary from /app/extra), else the first one that
    // exists of the build-time directory and the usual install locations.
    let candidates = [
        LOCALEDIR.to_string(),
        format!("{}/locale", PKGDATADIR),
        "/app/share/locale".to_string(),
    ];
    let dir = locale_dir(
        std::env::var("CARGO_LOCALEDIR")
            .ok()
            .filter(|d| !d.is_empty()),
        &candidates,
        |d| std::path::Path::new(d).is_dir(),
    );
    gettextrs::bindtextdomain(GETTEXT_PACKAGE, dir).expect("Unable to bind the text domain");

    gettextrs::textdomain(GETTEXT_PACKAGE).expect("Unable to switch to the text domain");

    // Register and include resources
    gio::resources_register_include!("cargo-app.gresource")
        .expect("Failed to register resources");

    let app = CargoApplication::new();
    app.run()
}

/// Picks the directory gettext reads translations from: `env` if given,
/// otherwise the first candidate that exists, otherwise the first candidate.
fn locale_dir(env: Option<String>, candidates: &[String], exists: impl Fn(&str) -> bool) -> String {
    if let Some(dir) = env {
        return dir;
    }
    candidates
        .iter()
        .find(|dir| exists(dir))
        .or_else(|| candidates.first())
        .cloned()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::locale_dir;

    fn candidates() -> Vec<String> {
        vec![
            "/usr/local/share/locale".to_string(),
            "/usr/local/share/cargo-app/locale".to_string(),
            "/app/share/locale".to_string(),
        ]
    }

    #[test]
    fn locale_dir_prefers_env() {
        let dir = locale_dir(
            Some("/app/extra/cargo/share/locale".to_string()),
            &candidates(),
            |_| true,
        );
        assert_eq!(dir, "/app/extra/cargo/share/locale");
    }

    #[test]
    fn locale_dir_takes_first_existing() {
        let dir = locale_dir(None, &candidates(), |d| d == "/app/share/locale");
        assert_eq!(dir, "/app/share/locale");
    }

    #[test]
    fn locale_dir_falls_back_to_first() {
        let dir = locale_dir(None, &candidates(), |_| false);
        assert_eq!(dir, "/usr/local/share/locale");
    }
}
