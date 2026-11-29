// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Test support: an in-memory server behind the `Protocol` trait.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::protocol::{
    ConnectionConfig, ProgressSender, Protocol, ProtocolError, ProtocolType, RemoteEntry, Result,
    TransferProgress,
};

#[derive(Debug, Clone)]
enum Node {
    Dir,
    File { data: Vec<u8>, mtime: i64, mode: u32 },
}

#[derive(Default)]
struct State {
    nodes: BTreeMap<String, Node>,
    offline: bool,
    listing_fails: bool,
}

/// In-memory server. Clones share the same state, so a test can keep one
/// handle while another one sits inside a `ConnectionHandle`.
#[derive(Clone)]
pub struct MemoryProtocol {
    state: Arc<Mutex<State>>,
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(i) => &path[..i],
        None => "/",
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl MemoryProtocol {
    pub fn new() -> Self {
        let mut state = State::default();
        state.nodes.insert("/".into(), Node::Dir);
        Self { state: Arc::new(Mutex::new(state)) }
    }

    pub fn with_dir(self, path: &str) -> Self {
        self.state.lock().unwrap().nodes.insert(path.into(), Node::Dir);
        self
    }

    pub fn with_file(self, path: &str, data: &[u8], mtime: i64) -> Self {
        self.state.lock().unwrap().nodes.insert(
            path.into(),
            Node::File { data: data.to_vec(), mtime, mode: 0o644 },
        );
        self
    }

    pub fn handle(&self) -> MemoryProtocol {
        self.clone()
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        match self.state.lock().unwrap().nodes.get(path) {
            Some(Node::File { data, .. }) => Some(data.clone()),
            _ => None,
        }
    }

    pub fn is_dir(&self, path: &str) -> bool {
        matches!(self.state.lock().unwrap().nodes.get(path), Some(Node::Dir))
    }

    pub fn set_offline(&self, offline: bool) {
        self.state.lock().unwrap().offline = offline;
    }

    /// Directory listings fail while everything else keeps working, like a
    /// transient error or a server that allows uploads but not listings.
    pub fn set_listing_fails(&self, fails: bool) {
        self.state.lock().unwrap().listing_fails = fails;
    }

    fn online(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        let state = self.state.lock().unwrap();
        if state.offline {
            return Err(ProtocolError::ConnectionFailed("server offline".into()));
        }
        Ok(state)
    }
}

#[async_trait]
impl Protocol for MemoryProtocol {
    async fn connect(&mut self, _config: &ConnectionConfig) -> Result<()> {
        self.online().map(|_| ())
    }

    async fn disconnect(&mut self) -> Result<()> {
        Ok(())
    }

    fn is_connected(&self) -> bool {
        true
    }

    async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>> {
        let state = self.online()?;
        if state.listing_fails {
            return Err(ProtocolError::ListFailed(format!("listing refused: {path}")));
        }
        if !matches!(state.nodes.get(path), Some(Node::Dir)) {
            return Err(ProtocolError::ListFailed(format!("no such directory: {path}")));
        }
        Ok(state
            .nodes
            .iter()
            .filter(|(p, _)| p.as_str() != path && parent(p) == path)
            .map(|(p, node)| {
                let name = p.rsplit('/').next().unwrap_or_default().to_string();
                match node {
                    Node::Dir => RemoteEntry {
                        name, is_dir: true, size: 0, modified: None,
                        permissions: Some("755".into()), owner: None,
                    },
                    Node::File { data, mtime, mode } => RemoteEntry {
                        name, is_dir: false, size: data.len() as u64, modified: Some(*mtime),
                        permissions: Some(format!("{:o}", mode)), owner: None,
                    },
                }
            })
            .collect())
    }

    async fn get_current_dir(&self) -> Result<String> {
        self.online().map(|_| "/".to_string())
    }

    async fn change_dir(&mut self, _path: &str) -> Result<()> {
        Ok(())
    }

    async fn download(&self, remote_path: &str, local_path: &Path, progress: Option<ProgressSender>) -> Result<()> {
        let data = match self.online()?.nodes.get(remote_path) {
            Some(Node::File { data, .. }) => data.clone(),
            _ => return Err(ProtocolError::TransferFailed(format!("no such file: {remote_path}"))),
        };
        std::fs::write(local_path, &data).map_err(|e| ProtocolError::TransferFailed(e.to_string()))?;
        if let Some(tx) = progress {
            let _ = tx.try_send(TransferProgress {
                bytes_transferred: data.len() as u64,
                total_bytes: Some(data.len() as u64),
            });
        }
        Ok(())
    }

    async fn upload(&self, local_path: &Path, remote_path: &str, progress: Option<ProgressSender>) -> Result<()> {
        let data = std::fs::read(local_path).map_err(|e| ProtocolError::TransferFailed(e.to_string()))?;
        let mut state = self.online()?;
        if !matches!(state.nodes.get(parent(remote_path)), Some(Node::Dir)) {
            return Err(ProtocolError::TransferFailed(format!("no such directory: {}", parent(remote_path))));
        }
        let len = data.len() as u64;
        state.nodes.insert(remote_path.into(), Node::File { data, mtime: now(), mode: 0o644 });
        drop(state);
        if let Some(tx) = progress {
            let _ = tx.try_send(TransferProgress { bytes_transferred: len, total_bytes: Some(len) });
        }
        Ok(())
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        let mut state = self.online()?;
        if state.nodes.contains_key(path) {
            return Err(ProtocolError::FileOperation(format!("exists: {path}")));
        }
        state.nodes.insert(path.into(), Node::Dir);
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let mut state = self.online()?;
        let node = state.nodes.remove(from).ok_or_else(|| ProtocolError::FileOperation(format!("missing: {from}")))?;
        state.nodes.insert(to.into(), node);
        Ok(())
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let mut state = self.online()?;
        match state.nodes.get(path) {
            Some(Node::File { .. }) => { state.nodes.remove(path); Ok(()) }
            _ => Err(ProtocolError::FileOperation(format!("no such file: {path}"))),
        }
    }

    async fn delete_dir(&self, path: &str) -> Result<()> {
        let mut state = self.online()?;
        state.nodes.remove(path);
        Ok(())
    }

    async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        let mut state = self.online()?;
        if let Some(Node::File { mode: m, .. }) = state.nodes.get_mut(path) {
            *m = mode;
        }
        Ok(())
    }

    fn protocol_type(&self) -> ProtocolType {
        ProtocolType::Sftp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connection::ConnectionHandle;

    #[test]
    fn memory_protocol_roundtrip_through_handle() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"hello", 100);
        let conn = ConnectionHandle::from_protocol(Box::new(server.handle()), "t@mem".into(), "/".into());
        let rt = crate::connection::runtime();
        let entries = rt.block_on(conn.list_dir("/srv")).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].name.as_str(), entries[0].size, entries[0].modified), ("a.txt", 5, Some(100)));

        let dir = std::env::temp_dir().join(format!("cargo-mem-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        rt.block_on(conn.download("/srv/a.txt", &dir.join("a.txt"), None)).unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hello");

        rt.block_on(conn.upload(&dir.join("a.txt"), "/srv/b.txt", None)).unwrap();
        assert_eq!(server.file("/srv/b.txt").as_deref(), Some(&b"hello"[..]));

        server.set_offline(true);
        assert!(rt.block_on(conn.list_dir("/srv")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
