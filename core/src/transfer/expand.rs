// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Turning a selection of files and folders into single-file transfers.

use std::path::Path;

use crate::connection::ConnectionHandle;
use crate::transfer::{Direction, Selection, TransferRequest};

/// `dir` + `/` + `name`, without doubling a trailing slash.
pub fn join_remote(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// Expand `selection` (entries of `local_dir` for uploads, of `remote_dir`
/// for downloads) into single-file transfers. Folders are walked
/// recursively; the destination folders are created on the way (errors are
/// ignored, e.g. when a folder already exists). Folders that cannot be read
/// are skipped.
pub async fn expand(
    conn: &ConnectionHandle,
    selection: &[Selection],
    local_dir: &Path,
    remote_dir: &str,
    direction: Direction,
) -> Vec<TransferRequest> {
    let mut transfers = Vec::new();
    let request = |filename: String, local_path, remote_path| TransferRequest {
        filename,
        local_path,
        remote_path,
        direction,
        overwrite: None,
    };

    for item in selection {
        let local_path = local_dir.join(&item.name);
        let remote_path = join_remote(remote_dir, &item.name);
        if !item.is_dir {
            transfers.push(request(item.name.clone(), local_path, remote_path));
            continue;
        }

        let mut dirs_to_walk = vec![(local_path, remote_path)];
        while let Some((ldir, rdir)) = dirs_to_walk.pop() {
            match direction {
                Direction::Upload => {
                    let _ = conn.mkdir(&rdir).await;
                    let Ok(entries) = std::fs::read_dir(&ldir) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let lpath = entry.path();
                        let rpath = join_remote(&rdir, &name);
                        if entry.file_type().is_ok_and(|t| t.is_dir()) {
                            dirs_to_walk.push((lpath, rpath));
                        } else {
                            transfers.push(request(name, lpath, rpath));
                        }
                    }
                }
                Direction::Download => {
                    let _ = std::fs::create_dir_all(&ldir);
                    let Ok(entries) = conn.list_dir(&rdir).await else {
                        continue;
                    };
                    for entry in entries {
                        let lpath = ldir.join(&entry.name);
                        let rpath = join_remote(&rdir, &entry.name);
                        if entry.is_dir {
                            dirs_to_walk.push((lpath, rpath));
                        } else {
                            transfers.push(request(entry.name, lpath, rpath));
                        }
                    }
                }
            }
        }
    }
    transfers
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::connection::{runtime, ConnectionHandle};
    use crate::testing::MemoryProtocol;
    use crate::transfer::{Direction, Selection, TransferRequest};

    fn tmp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cargo-expand-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn key(r: &TransferRequest) -> (String, PathBuf, String, Direction) {
        (r.filename.clone(), r.local_path.clone(), r.remote_path.clone(), r.direction)
    }

    #[test]
    fn join_remote_handles_trailing_slash() {
        assert_eq!(join_remote("/a/", "b"), "/a/b");
        assert_eq!(join_remote("/a", "b"), "/a/b");
        assert_eq!(join_remote("/", "b"), "/b");
    }

    #[test]
    fn upload_expands_folders_and_creates_remote_dirs() {
        let local = tmp();
        std::fs::create_dir_all(local.join("proj/sub")).unwrap();
        std::fs::write(local.join("top.txt"), b"t").unwrap();
        std::fs::write(local.join("proj/x.txt"), b"x").unwrap();
        std::fs::write(local.join("proj/sub/y.txt"), b"y").unwrap();
        let server = MemoryProtocol::new().with_dir("/srv");
        let conn = ConnectionHandle::from_protocol(Box::new(server.handle()), "t".into(), "/".into());

        let selection = vec![
            Selection { name: "proj".into(), is_dir: true },
            Selection { name: "top.txt".into(), is_dir: false },
        ];
        let mut got: Vec<_> = runtime()
            .block_on(expand(&conn, &selection, &local, "/srv", Direction::Upload))
            .iter()
            .map(key)
            .collect();
        got.sort();

        let mut want = vec![
            ("top.txt".to_string(), local.join("top.txt"), "/srv/top.txt".to_string(), Direction::Upload),
            ("x.txt".to_string(), local.join("proj/x.txt"), "/srv/proj/x.txt".to_string(), Direction::Upload),
            ("y.txt".to_string(), local.join("proj/sub/y.txt"), "/srv/proj/sub/y.txt".to_string(), Direction::Upload),
        ];
        want.sort();
        assert_eq!(got, want);
        assert!(server.is_dir("/srv/proj"));
        assert!(server.is_dir("/srv/proj/sub"));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn download_expands_remote_folders_and_creates_local_dirs() {
        let local = tmp();
        let server = MemoryProtocol::new()
            .with_dir("/srv")
            .with_dir("/srv/proj")
            .with_dir("/srv/proj/sub")
            .with_file("/srv/proj/x.txt", b"x", 1)
            .with_file("/srv/proj/sub/y.txt", b"y", 1);
        let conn = ConnectionHandle::from_protocol(Box::new(server.handle()), "t".into(), "/".into());

        let selection = vec![Selection { name: "proj".into(), is_dir: true }];
        let mut got: Vec<_> = runtime()
            .block_on(expand(&conn, &selection, &local, "/srv/", Direction::Download))
            .iter()
            .map(key)
            .collect();
        got.sort();

        let mut want = vec![
            ("x.txt".to_string(), local.join("proj/x.txt"), "/srv/proj/x.txt".to_string(), Direction::Download),
            ("y.txt".to_string(), local.join("proj/sub/y.txt"), "/srv/proj/sub/y.txt".to_string(), Direction::Download),
        ];
        want.sort();
        assert_eq!(got, want);
        assert!(local.join("proj/sub").is_dir());
        let _ = std::fs::remove_dir_all(&local);
    }
}
