// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Local listings and small helpers.

use std::path::Path;

use crate::{FfiEntry, FfiError};

/// List a local directory; dotfiles only with `show_hidden`.
#[uniffi::export]
pub fn list_local_dir(path: String, show_hidden: bool) -> Result<Vec<FfiEntry>, FfiError> {
    Ok(cargo_core::local::list_dir(Path::new(&path), show_hidden)?
        .into_iter()
        .map(FfiEntry::from)
        .collect())
}

/// Human-readable size, e.g. `"1.5 MB"`.
#[uniffi::export]
pub fn format_size(bytes: u64) -> String {
    cargo_core::format::format_size(bytes)
}

/// Join a remote directory and a name with exactly one `/`.
#[uniffi::export]
pub fn join_remote(dir: String, name: String) -> String {
    cargo_core::transfer::join_remote(&dir, &name)
}
