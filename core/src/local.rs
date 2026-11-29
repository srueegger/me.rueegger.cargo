// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Reading local directories in the same shape as remote listings.

use std::path::Path;

use crate::protocol::RemoteEntry;

/// List `path`. Hidden entries (name starts with `.`) are left out unless
/// `show_hidden` is set. Entries whose metadata cannot be read are kept with
/// size 0 and no date. The order is unspecified; callers sort.
pub fn list_dir(path: &Path, show_hidden: bool) -> std::io::Result<Vec<RemoteEntry>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(path)?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let metadata = entry.metadata().ok();
        entries.push(RemoteEntry {
            name,
            is_dir: metadata.as_ref().is_some_and(|m| m.is_dir()),
            size: metadata.as_ref().map_or(0, |m| m.len()),
            modified: metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
            permissions: permissions(metadata.as_ref()),
            owner: None,
        });
    }
    Ok(entries)
}

#[cfg(unix)]
fn permissions(metadata: Option<&std::fs::Metadata>) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    metadata.map(|m| format!("{:o}", m.permissions().mode() & 0o7777))
}

#[cfg(not(unix))]
fn permissions(_metadata: Option<&std::fs::Metadata>) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_files_dirs_and_hides_dotfiles() {
        let dir = std::env::temp_dir().join(format!("cargo-local-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), b"12345").unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();

        let mut visible: Vec<(String, bool)> = list_dir(&dir, false).unwrap().into_iter().map(|e| (e.name, e.is_dir)).collect();
        visible.sort();
        assert_eq!(visible, vec![("a.txt".to_string(), false), ("sub".to_string(), true)]);
        assert_eq!(list_dir(&dir, true).unwrap().len(), 3);
        let a = list_dir(&dir, false).unwrap().into_iter().find(|e| e.name == "a.txt").unwrap();
        assert_eq!(a.size, 5);
        assert!(a.modified.is_some());
        #[cfg(unix)]
        assert_eq!(a.permissions.as_deref().map(|p| p.len() >= 3), Some(true));
        assert!(list_dir(&dir.join("missing"), false).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
