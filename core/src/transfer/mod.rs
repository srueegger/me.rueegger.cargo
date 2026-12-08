// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Decisions for transfers whose destination already exists.
//!
//! The frontend asks the user (or applies a remembered choice) and passes
//! the resulting [`ConflictAction`] to [`should_transfer`].

use crate::protocol::RemoteEntry;

pub mod expand;
pub mod model;
pub mod queue;
pub mod rate;

pub use expand::{expand, join_remote};
pub use model::*;
pub use queue::{ConflictResolver, QueueSummary, TransferInfo, TransferObserver, TransferQueue, OVERWRITTEN_FILE_REMOVED, REMOTE_CHANGED};
pub use rate::RateMeter;

/// What to do when a destination file already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAction {
    Overwrite,
    OverwriteIfSizeDiffers,
    OverwriteIfNewer,
    Skip,
    Rename,
    /// Continue the existing destination where it ends, if
    /// [`resume_offset`] finds it a safe start; otherwise overwrite it.
    Resume,
}

/// Where to continue an existing destination when the user chose
/// [`ConflictAction::Resume`]; `None` means overwrite from the start.
///
/// Without a fingerprint of the source from an earlier start, only size and
/// time can tell a partial copy of this source from another file: a partial
/// copy is smaller than its source and was written after the source last
/// changed. An older destination is an old version of the file, not a copy
/// of this one. Times have a granularity of one second, so an equal time
/// does not count as newer. Anything unknown starts over: a file sent
/// twice is cheaper than a wrong one.
pub fn resume_offset(
    source_size: u64,
    source_modified: Option<i64>,
    dest_size: Option<u64>,
    dest_modified: Option<i64>,
) -> Option<u64> {
    match (dest_size, source_modified, dest_modified) {
        (Some(dest), Some(source_time), Some(dest_time)) if dest < source_size && dest_time > source_time => {
            Some(dest)
        }
        _ => None,
    }
}

/// Get local file metadata (size, modified timestamp as unix epoch).
pub fn local_file_info(path: &std::path::Path) -> Option<(u64, Option<i64>)> {
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    Some((size, modified))
}

/// Find a file by name in a remote directory listing.
pub fn remote_file_exists<'a>(
    entries: &'a [RemoteEntry],
    filename: &str,
) -> Option<&'a RemoteEntry> {
    entries.iter().find(|e| e.name == filename && !e.is_dir)
}

/// Determine whether a transfer should proceed based on the conflict action
/// and source/destination metadata.
///
/// Returns `(should_transfer, destination_path)` — the path may be renamed.
/// `dest_size` is `None` when the destination may exist but could not be
/// inspected (its folder listing failed).
pub fn should_transfer(
    action: ConflictAction,
    source_size: u64,
    source_modified: Option<i64>,
    dest_size: Option<u64>,
    dest_modified: Option<i64>,
    dest_path: &str,
) -> (bool, String) {
    match action {
        ConflictAction::Overwrite => (true, dest_path.to_string()),
        ConflictAction::OverwriteIfSizeDiffers => {
            // Unknown size: transfer rather than silently keep stale data
            (dest_size != Some(source_size), dest_path.to_string())
        }
        ConflictAction::OverwriteIfNewer => match (source_modified, dest_modified) {
            (Some(src), Some(dst)) => (src > dst, dest_path.to_string()),
            _ => (true, dest_path.to_string()),
        },
        ConflictAction::Skip => (false, dest_path.to_string()),
        // Where to start is `resume_offset`'s decision; either way the
        // destination is written.
        ConflictAction::Resume => (true, dest_path.to_string()),
        ConflictAction::Rename => {
            let renamed = generate_rename(dest_path);
            (true, renamed)
        }
    }
}

/// Generate a renamed path: `file.txt` → `file (1).txt`
fn generate_rename(path: &str) -> String {
    let (dir, filename) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    let (stem, ext) = match filename.rfind('.') {
        Some(i) => (&filename[..i], &filename[i..]),
        None => (filename, ""),
    };
    format!("{}{} (1){}", dir, stem, ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_keeps_directory_and_extension() {
        assert_eq!(generate_rename("/srv/www/index.html"), "/srv/www/index (1).html");
        assert_eq!(generate_rename("README"), "README (1)");
        assert_eq!(generate_rename("/tmp/archive.tar.gz"), "/tmp/archive.tar (1).gz");
    }

    #[test]
    fn decisions_follow_the_action() {
        let dest = "/remote/file.txt";
        assert_eq!(should_transfer(ConflictAction::Overwrite, 1, None, Some(1), None, dest), (true, dest.into()));
        assert_eq!(should_transfer(ConflictAction::Skip, 1, None, Some(2), None, dest), (false, dest.into()));
        assert!(!should_transfer(ConflictAction::OverwriteIfSizeDiffers, 5, None, Some(5), None, dest).0);
        assert!(should_transfer(ConflictAction::OverwriteIfSizeDiffers, 5, None, Some(6), None, dest).0);
        assert!(should_transfer(ConflictAction::OverwriteIfNewer, 0, Some(20), Some(0), Some(10), dest).0);
        assert!(!should_transfer(ConflictAction::OverwriteIfNewer, 0, Some(10), Some(0), Some(20), dest).0);
        // Unknown timestamps: transfer rather than silently keep stale data
        assert!(should_transfer(ConflictAction::OverwriteIfNewer, 0, None, Some(0), Some(20), dest).0);
        // Unknown destination size: same rule
        assert!(should_transfer(ConflictAction::OverwriteIfSizeDiffers, 5, None, None, None, dest).0);
        assert_eq!(
            should_transfer(ConflictAction::Rename, 0, None, Some(0), None, dest),
            (true, "/remote/file (1).txt".into())
        );
    }

    #[test]
    fn resume_offset_needs_a_smaller_newer_destination() {
        // Smaller and newer: a partial copy of this source.
        assert_eq!(resume_offset(100, Some(10), Some(40), Some(20)), Some(40));
        // Smaller but older: an old version of the file.
        assert_eq!(resume_offset(100, Some(20), Some(40), Some(10)), None);
        // Same second: cannot tell which came first.
        assert_eq!(resume_offset(100, Some(10), Some(40), Some(10)), None);
        // Same size or larger: nothing to continue.
        assert_eq!(resume_offset(100, Some(10), Some(100), Some(20)), None);
        assert_eq!(resume_offset(100, Some(10), Some(150), Some(20)), None);
        // A time or the size is missing.
        assert_eq!(resume_offset(100, None, Some(40), Some(20)), None);
        assert_eq!(resume_offset(100, Some(10), Some(40), None), None);
        assert_eq!(resume_offset(100, Some(10), None, Some(20)), None);
    }

    #[test]
    fn resume_always_transfers() {
        let dest = "/remote/file.txt";
        assert_eq!(should_transfer(ConflictAction::Resume, 5, Some(1), Some(2), Some(9), dest), (true, dest.into()));
        assert_eq!(should_transfer(ConflictAction::Resume, 5, None, None, None, dest), (true, dest.into()));
    }

    #[test]
    fn remote_lookup_ignores_directories() {
        let entry = |name: &str, is_dir| RemoteEntry {
            name: name.into(),
            is_dir,
            size: 0,
            modified: None,
            permissions: None,
            owner: None,
        };
        let entries = vec![entry("a", true), entry("b", false)];
        assert!(remote_file_exists(&entries, "a").is_none());
        assert!(remote_file_exists(&entries, "b").is_some());
    }
}
