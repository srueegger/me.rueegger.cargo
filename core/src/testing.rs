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
use std::time::Duration;

use async_trait::async_trait;

use crate::host_keys::HostKeyVerifier;
use crate::protocol::{
    ConnectionConfig, ProgressSender, ProgressThrottle, Protocol, ProtocolError, ProtocolType,
    RemoteEntry, Result, TransferControl,
};

/// Step size of a slowed-down transfer (`set_chunk_delay`).
const CHUNK: usize = 4096;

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
    chunk_delay: Option<Duration>,
    /// Transfers that still fail before touching any file.
    failing_transfers: usize,
    delete_delay: Option<Duration>,
    delete_fails: bool,
    connects: usize,
    /// Handles get ascending ids; those below `dropped_below` lost their
    /// connection without knowing it (`drop_connections`).
    next_id: u64,
    dropped_below: u64,
    drop_error: Option<fn(String) -> ProtocolError>,
}

/// In-memory server. Clones share the same state, so a test can keep one
/// handle while another one sits inside a `ConnectionHandle`. Each handle
/// is a connection of its own: `disconnect` ends only that one.
#[derive(Clone)]
pub struct MemoryProtocol {
    state: Arc<Mutex<State>>,
    connected: bool,
    id: u64,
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
        state.next_id = 1;
        Self { state: Arc::new(Mutex::new(state)), connected: true, id: 0 }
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

    /// Another connection to the same server.
    pub fn handle(&self) -> MemoryProtocol {
        let id = Self::new_id(&mut self.state.lock().unwrap());
        Self { state: self.state.clone(), connected: true, id }
    }

    fn new_id(state: &mut State) -> u64 {
        state.next_id += 1;
        state.next_id - 1
    }

    /// Every connection open so far dies on the server side, while the
    /// handles keep reporting `is_connected()`. Their operations then fail
    /// with `error`, the way a protocol reports a broken connection (FTP and
    /// SFTP mostly as `TransferFailed`). Connections opened later work.
    pub fn drop_connections(&self, error: fn(String) -> ProtocolError) {
        let mut state = self.state.lock().unwrap();
        state.dropped_below = state.next_id;
        state.drop_error = Some(error);
    }

    /// A handle that went through `connect`, like a frontend's browse
    /// connection. Fails while the server is offline.
    pub fn connected_handle(&self) -> Result<MemoryProtocol> {
        self.count_connect()?;
        Ok(self.handle())
    }

    /// How often `connect` was called, over all handles of this server.
    pub fn connect_count(&self) -> usize {
        self.state.lock().unwrap().connects
    }

    fn count_connect(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        state.connects += 1;
        if state.offline {
            return Err(ProtocolError::ConnectionFailed("server offline".into()));
        }
        Ok(())
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        match self.state.lock().unwrap().nodes.get(path) {
            Some(Node::File { data, .. }) => Some(data.clone()),
            _ => None,
        }
    }

    /// Replace or create a file behind the queue's back, like another
    /// client writing to the server.
    pub fn set_file(&self, path: &str, data: &[u8], mtime: i64) {
        self.state.lock().unwrap().nodes.insert(
            path.into(),
            Node::File { data: data.to_vec(), mtime, mode: 0o644 },
        );
    }

    /// Remove a file behind the queue's back.
    pub fn remove_file(&self, path: &str) {
        self.state.lock().unwrap().nodes.remove(path);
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

    /// Slow transfers down: copy in 4 KB steps with this pause in between,
    /// checking the `TransferControl` before every step.
    pub fn set_chunk_delay(&self, delay: Duration) {
        self.state.lock().unwrap().chunk_delay = Some(delay);
    }

    /// The next transfer (upload or download) fails before it opens or
    /// writes anything, like a refused STOR or a failed SFTP open.
    pub fn fail_next_transfer(&self) {
        self.state.lock().unwrap().failing_transfers += 1;
    }

    /// Deleting a file waits this long first.
    pub fn set_delete_delay(&self, delay: Duration) {
        self.state.lock().unwrap().delete_delay = Some(delay);
    }

    /// Deleting files fails while set, like a server without the right.
    pub fn set_delete_fails(&self, fails: bool) {
        self.state.lock().unwrap().delete_fails = fails;
    }

    fn injected_failure(&self) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if state.failing_transfers > 0 {
            state.failing_transfers -= 1;
            return Err(ProtocolError::TransferFailed("injected failure before writing".into()));
        }
        Ok(())
    }

    fn chunk_delay(&self) -> Option<Duration> {
        self.state.lock().unwrap().chunk_delay
    }

    /// Copy `data` in steps through `write`, honouring `control` and the
    /// chunk delay. Progress counts from `offset`.
    async fn copy(
        &self,
        data: &[u8],
        offset: u64,
        throttle: &mut ProgressThrottle,
        control: &TransferControl,
        mut write: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let delay = self.chunk_delay();
        let step = if delay.is_some() { CHUNK } else { data.len().max(1) };
        let mut done = offset;
        throttle.report(done);
        // Like the real protocols: stopping early reports what was written.
        let stop = |throttle: &mut ProgressThrottle, done: u64, e: ProtocolError| {
            throttle.finish(done);
            Err(e)
        };
        for (i, chunk) in data.chunks(step).enumerate() {
            if i > 0 {
                if let Some(delay) = delay {
                    // Pause between steps, but wake up at once on a request.
                    if let Ok(interruption) = tokio::time::timeout(delay, control.interrupted()).await {
                        return stop(throttle, done, ProtocolError::Interrupted(interruption));
                    }
                }
            }
            if let Some(interruption) = control.requested() {
                return stop(throttle, done, ProtocolError::Interrupted(interruption));
            }
            if let Err(e) = write(chunk) {
                return stop(throttle, done, e);
            }
            done += chunk.len() as u64;
            throttle.report(done);
        }
        // Once the last step is written the transfer counts as complete.
        throttle.finish(done);
        Ok(())
    }

    fn online(&self) -> Result<std::sync::MutexGuard<'_, State>> {
        if !self.connected {
            return Err(ProtocolError::NotConnected);
        }
        let state = self.state.lock().unwrap();
        if self.id < state.dropped_below {
            if let Some(error) = state.drop_error {
                return Err(error("connection reset by peer".into()));
            }
        }
        if state.offline {
            return Err(ProtocolError::ConnectionFailed("server offline".into()));
        }
        Ok(state)
    }
}

#[async_trait]
impl Protocol for MemoryProtocol {
    async fn connect(&mut self, _config: &ConnectionConfig, _verifier: Arc<dyn HostKeyVerifier>) -> Result<()> {
        self.count_connect()?;
        self.connected = true;
        self.id = Self::new_id(&mut self.state.lock().unwrap());
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        self.connected = false;
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.connected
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

    async fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()> {
        use std::io::{Seek, SeekFrom, Write};

        let failed = |e: std::io::Error| ProtocolError::TransferFailed(e.to_string());
        self.injected_failure()?;
        let data = match self.online()?.nodes.get(remote_path) {
            Some(Node::File { data, .. }) => data.clone(),
            _ => return Err(ProtocolError::TransferFailed(format!("no such file: {remote_path}"))),
        };
        if offset > data.len() as u64 {
            return Err(ProtocolError::TransferFailed(format!("offset {offset} beyond end of {remote_path}")));
        }
        let mut file = if offset == 0 {
            std::fs::File::create(local_path).map_err(failed)?
        } else {
            let mut file = std::fs::OpenOptions::new().write(true).open(local_path).map_err(failed)?;
            if file.metadata().map_err(failed)?.len() < offset {
                return Err(ProtocolError::TransferFailed(format!(
                    "{} is shorter than offset {offset}",
                    local_path.display()
                )));
            }
            file.set_len(offset).map_err(failed)?;
            file.seek(SeekFrom::Start(offset)).map_err(failed)?;
            file
        };
        let mut throttle = ProgressThrottle::new(progress, Some(data.len() as u64));
        self.copy(&data[offset as usize..], offset, &mut throttle, control, |chunk| {
            file.write_all(chunk).map_err(failed)
        })
        .await
    }

    async fn upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()> {
        self.injected_failure()?;
        let data = std::fs::read(local_path).map_err(|e| ProtocolError::TransferFailed(e.to_string()))?;
        if offset > data.len() as u64 {
            return Err(ProtocolError::TransferFailed(format!(
                "offset {offset} beyond end of {}",
                local_path.display()
            )));
        }
        {
            let mut state = self.online()?;
            if !matches!(state.nodes.get(parent(remote_path)), Some(Node::Dir)) {
                return Err(ProtocolError::TransferFailed(format!("no such directory: {}", parent(remote_path))));
            }
            let kept = match (offset, state.nodes.get(remote_path)) {
                (0, _) => Vec::new(),
                (_, Some(Node::File { data, .. })) if data.len() as u64 >= offset => data[..offset as usize].to_vec(),
                _ => {
                    return Err(ProtocolError::TransferFailed(format!(
                        "{remote_path} is shorter than offset {offset}"
                    )));
                }
            };
            state.nodes.insert(remote_path.into(), Node::File { data: kept, mtime: now(), mode: 0o644 });
        }
        let mut throttle = ProgressThrottle::new(progress, Some(data.len() as u64));
        self.copy(&data[offset as usize..], offset, &mut throttle, control, |chunk| {
            match self.online()?.nodes.get_mut(remote_path) {
                Some(Node::File { data, mtime, .. }) => {
                    data.extend_from_slice(chunk);
                    *mtime = now();
                    Ok(())
                }
                _ => Err(ProtocolError::TransferFailed(format!("{remote_path} vanished during upload"))),
            }
        })
        .await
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
        let delay = self.state.lock().unwrap().delete_delay;
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let mut state = self.online()?;
        if state.delete_fails {
            return Err(ProtocolError::FileOperation(format!("permission denied: {path}")));
        }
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
    use crate::protocol::{Interruption, TransferProgress};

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
        rt.block_on(conn.download("/srv/a.txt", &dir.join("a.txt"), 0, None, TransferControl::new())).unwrap();
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"hello");

        rt.block_on(conn.upload(&dir.join("a.txt"), "/srv/b.txt", 0, None, TransferControl::new())).unwrap();
        assert_eq!(server.file("/srv/b.txt").as_deref(), Some(&b"hello"[..]));

        server.set_offline(true);
        assert!(rt.block_on(conn.list_dir("/srv")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("cargo-mem-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn drain(rx: &async_channel::Receiver<TransferProgress>) -> Vec<TransferProgress> {
        let mut events = Vec::new();
        while let Ok(p) = rx.try_recv() {
            events.push(p);
        }
        events
    }

    #[test]
    fn memory_download_resumes_at_offset() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"0123456789", 100);
        let dir = scratch();
        let local = dir.join("a.txt");
        std::fs::write(&local, b"0123").unwrap();
        let (tx, rx) = async_channel::unbounded();
        crate::connection::runtime()
            .block_on(server.download("/srv/a.txt", &local, 4, Some(tx), &TransferControl::new()))
            .unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"0123456789");
        let events = drain(&rx);
        assert!(events.first().expect("progress").bytes_transferred >= 4);
        assert_eq!(events.last().unwrap().bytes_transferred, 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_upload_resumes_at_offset() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"0123", 100);
        let dir = scratch();
        let local = dir.join("a.txt");
        std::fs::write(&local, b"0123456789").unwrap();
        let (tx, rx) = async_channel::unbounded();
        crate::connection::runtime()
            .block_on(server.upload(&local, "/srv/a.txt", 4, Some(tx), &TransferControl::new()))
            .unwrap();
        assert_eq!(server.file("/srv/a.txt").as_deref(), Some(&b"0123456789"[..]));
        let events = drain(&rx);
        assert!(events.first().expect("progress").bytes_transferred >= 4);
        assert_eq!(events.last().unwrap().bytes_transferred, 10);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_offset_zero_rewrites_destination() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"new", 100);
        let dir = scratch();
        let local = dir.join("a.txt");
        std::fs::write(&local, b"old and longer").unwrap();
        let rt = crate::connection::runtime();
        rt.block_on(server.download("/srv/a.txt", &local, 0, None, &TransferControl::new())).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"new");
        std::fs::write(&local, b"up").unwrap();
        rt.block_on(server.upload(&local, "/srv/a.txt", 0, None, &TransferControl::new())).unwrap();
        assert_eq!(server.file("/srv/a.txt").as_deref(), Some(&b"up"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn stops_on(interruption: Interruption) {
        // 64 steps of 4 KB at 20 ms take about 1.3 s, far longer than the
        // 30 ms until the trigger, even on a loaded machine.
        const SIZE: usize = 256 * 1024;
        let data: Vec<u8> = (0..SIZE).map(|i| (i % 251) as u8).collect();
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/big.bin", &data, 100);
        server.set_chunk_delay(Duration::from_millis(20));
        let dir = scratch();
        let local = dir.join("big.bin");
        let control = TransferControl::new();
        let rt = crate::connection::runtime();
        let trigger = control.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            match interruption {
                Interruption::Pause => trigger.pause(),
                Interruption::Cancel => trigger.cancel(),
            }
        });
        let started = std::time::Instant::now();
        let result = rt.block_on(server.download("/srv/big.bin", &local, 0, None, &control));
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
        assert!(matches!(result, Err(ProtocolError::Interrupted(i)) if i == interruption), "{result:?}");
        let len = std::fs::metadata(&local).unwrap().len() as usize;
        assert!(len > 0 && len < SIZE, "partial length {len}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_transfer_stops_on_pause() {
        stops_on(Interruption::Pause);
    }

    #[test]
    fn memory_transfer_stops_on_cancel() {
        stops_on(Interruption::Cancel);
    }

    #[test]
    fn memory_upload_stops_on_cancel() {
        let data = vec![7u8; 256 * 1024];
        let server = MemoryProtocol::new().with_dir("/srv");
        server.set_chunk_delay(Duration::from_millis(20));
        let dir = scratch();
        let local = dir.join("big.bin");
        std::fs::write(&local, &data).unwrap();
        let control = TransferControl::new();
        let rt = crate::connection::runtime();
        let trigger = control.clone();
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            trigger.cancel();
        });
        let started = std::time::Instant::now();
        let result = rt.block_on(server.upload(&local, "/srv/big.bin", 0, None, &control));
        assert!(started.elapsed() < Duration::from_secs(1), "took {:?}", started.elapsed());
        assert!(matches!(result, Err(ProtocolError::Interrupted(Interruption::Cancel))), "{result:?}");
        let len = server.file("/srv/big.bin").map(|d| d.len()).unwrap_or(0);
        assert!(len > 0 && len < data.len(), "partial length {len}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_requested_and_interrupted() {
        let control = TransferControl::new();
        assert_eq!(control.requested(), None);
        let rt = crate::connection::runtime();
        let waiter = control.clone();
        let task = rt.spawn(async move { waiter.interrupted().await });
        std::thread::sleep(Duration::from_millis(20));
        control.pause();
        assert_eq!(rt.block_on(task).unwrap(), Interruption::Pause);
        assert_eq!(control.requested(), Some(Interruption::Pause));
        // Cancel wins over an earlier pause; a later pause does not undo it.
        control.cancel();
        control.pause();
        assert_eq!(control.requested(), Some(Interruption::Cancel));
        assert_eq!(rt.block_on(control.interrupted()), Interruption::Cancel);
    }

    #[test]
    fn progress_throttle_limits_rate() {
        let (tx, rx) = async_channel::unbounded();
        let mut throttle = ProgressThrottle::new(Some(tx), Some(1000));
        for i in 1..=1000 {
            throttle.report(i);
        }
        let events = drain(&rx);
        assert!(!events.is_empty() && events.len() <= 2, "{} events", events.len());
        throttle.finish(1000);
        let events = drain(&rx);
        assert_eq!(events.len(), 1);
        assert_eq!((events[0].bytes_transferred, events[0].total_bytes), (1000, Some(1000)));
    }

    #[test]
    fn progress_throttle_reports_again_after_interval() {
        let (tx, rx) = async_channel::unbounded();
        let mut throttle = ProgressThrottle::new(Some(tx), None);
        throttle.report(1);
        std::thread::sleep(Duration::from_millis(120));
        throttle.report(2);
        assert_eq!(drain(&rx).iter().map(|p| p.bytes_transferred).collect::<Vec<_>>(), vec![1, 2]);
        ProgressThrottle::new(None, None).finish(3);
    }
}
