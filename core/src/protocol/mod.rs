// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

pub mod error;
pub mod ftp;
pub mod sftp;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Notify;

pub use error::{ProtocolError, Result};

use crate::host_keys::HostKeyVerifier;

/// Supported protocol types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtocolType {
    Ftp,
    Ftps,
    Sftp,
}

impl std::fmt::Display for ProtocolType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ftp => write!(f, "FTP"),
            Self::Ftps => write!(f, "FTPS"),
            Self::Sftp => write!(f, "SFTP"),
        }
    }
}

/// SSH authentication method.
#[derive(Debug, Clone)]
pub enum AuthMethod {
    Password(String),
    KeyFile {
        path: String,
        passphrase: Option<String>,
    },
    Agent,
}

/// Connection configuration for a remote server.
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    pub protocol: ProtocolType,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthMethod,
}

impl ConnectionConfig {
    pub fn default_port(protocol: ProtocolType) -> u16 {
        match protocol {
            ProtocolType::Ftp | ProtocolType::Ftps => 21,
            ProtocolType::Sftp => 22,
        }
    }

    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// A single entry in a remote directory listing.
#[derive(Debug, Clone)]
pub struct RemoteEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
    pub permissions: Option<String>,
    pub owner: Option<String>,
}

/// Progress information for a file transfer.
#[derive(Debug, Clone)]
pub struct TransferProgress {
    pub bytes_transferred: u64,
    pub total_bytes: Option<u64>,
}

/// Sender type for progress updates during transfers.
pub type ProgressSender = async_channel::Sender<TransferProgress>;

/// Why a running transfer was asked to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interruption {
    Pause,
    Cancel,
}

const RUN: u8 = 0;
const PAUSE: u8 = 1;
const CANCEL: u8 = 2;

#[derive(Default)]
struct ControlState {
    state: AtomicU8,
    notify: Notify,
}

/// Shared switch that lets a frontend pause or cancel a running transfer.
///
/// Clones share the same state. The transfer loop checks `requested()` before
/// every chunk and races blocking reads and writes against `interrupted()`.
/// A cancel overrides an earlier pause; a later pause does not undo a cancel.
#[derive(Clone, Default)]
pub struct TransferControl(Arc<ControlState>);

impl TransferControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the transfer to stop and keep its partial file.
    pub fn pause(&self) {
        let _ = self.0.state.compare_exchange(RUN, PAUSE, Ordering::SeqCst, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    /// Ask the transfer to stop for good.
    pub fn cancel(&self) {
        self.0.state.store(CANCEL, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    /// The pending interruption, `None` while the transfer may go on.
    pub fn requested(&self) -> Option<Interruption> {
        match self.0.state.load(Ordering::SeqCst) {
            PAUSE => Some(Interruption::Pause),
            CANCEL => Some(Interruption::Cancel),
            _ => None,
        }
    }

    /// Resolves once a pause or cancel is requested, for `tokio::select!`.
    pub async fn interrupted(&self) -> Interruption {
        loop {
            // Register before checking, so a request between the check and
            // the await still wakes us.
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(interruption) = self.requested() {
                return interruption;
            }
            notified.await;
        }
    }
}

/// Minimum time between two progress events of one transfer.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Sends progress events at most every `PROGRESS_INTERVAL`, plus a final one.
pub struct ProgressThrottle {
    tx: Option<ProgressSender>,
    total: Option<u64>,
    last_sent: Option<Instant>,
}

impl ProgressThrottle {
    pub fn new(tx: Option<ProgressSender>, total: Option<u64>) -> Self {
        Self { tx, total, last_sent: None }
    }

    /// Report the bytes transferred so far; dropped if the last event was
    /// sent less than `PROGRESS_INTERVAL` ago.
    pub fn report(&mut self, transferred: u64) {
        if self.last_sent.is_some_and(|t| t.elapsed() < PROGRESS_INTERVAL) {
            return;
        }
        self.send(transferred);
    }

    /// Always send one last event, e.g. when the transfer completes.
    pub fn finish(&mut self, transferred: u64) {
        self.send(transferred);
    }

    fn send(&mut self, transferred: u64) {
        self.last_sent = Some(Instant::now());
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(TransferProgress { bytes_transferred: transferred, total_bytes: self.total });
        }
    }
}

/// Size of one copy step in the transfer loops.
const CHUNK_SIZE: usize = 32 * 1024;

/// How long cleaning up after an interruption (reading the FTP transfer
/// reply, closing an SFTP handle) may take before the connection (FTP) or the
/// file handle (SFTP) is given up. Together with noticing the request this
/// stays below the 1 s within which a pause or cancel must take effect.
const INTERRUPT_CLEANUP_TIMEOUT: Duration = Duration::from_millis(500);

/// Copies `reader` to `writer` until the end of `reader` and returns the bytes
/// copied plus `offset`, the position the copy started at.
///
/// Every read and write is raced against `control`, so a stalled network call
/// cannot hold up a pause or cancel. Between reading and writing a chunk the
/// request is checked as well: with both sides ready, the race alone would
/// never pick the request. A request arriving after the last chunk is written
/// is ignored, the transfer counts as complete. The caller flushes or
/// finalizes the writer and sends the final progress event.
///
/// When the copy stops early (error or interruption), one last progress
/// event reports the bytes written completely so far. The queue uses it as
/// the size its partial file can have at most (plus a chunk that may have
/// been written in part).
async fn copy_with_control<R, W>(
    reader: &mut R,
    writer: &mut W,
    offset: u64,
    throttle: &mut ProgressThrottle,
    control: &TransferControl,
) -> Result<u64>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
    W: tokio::io::AsyncWrite + Unpin + ?Sized,
{
    let mut done = offset;
    match copy_chunks(reader, writer, &mut done, throttle, control).await {
        Ok(()) => Ok(done),
        Err(e) => {
            throttle.finish(done);
            Err(e)
        }
    }
}

/// The loop of `copy_with_control`; `done` counts the bytes written.
async fn copy_chunks<R, W>(
    reader: &mut R,
    writer: &mut W,
    done: &mut u64,
    throttle: &mut ProgressThrottle,
    control: &TransferControl,
) -> Result<()>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
    W: tokio::io::AsyncWrite + Unpin + ?Sized,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let failed = |e: std::io::Error| ProtocolError::TransferFailed(e.to_string());
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = tokio::select! {
            biased;
            read = reader.read(&mut buf) => read.map_err(failed)?,
            interruption = control.interrupted() => return Err(ProtocolError::Interrupted(interruption)),
        };
        if n == 0 {
            return Ok(());
        }
        if let Some(interruption) = control.requested() {
            return Err(ProtocolError::Interrupted(interruption));
        }
        tokio::select! {
            biased;
            written = writer.write_all(&buf[..n]) => written.map_err(failed)?,
            interruption = control.interrupted() => return Err(ProtocolError::Interrupted(interruption)),
        }
        *done += n as u64;
        throttle.report(*done);
    }
}

/// Opens the local target of a download: rewritten for `offset == 0`,
/// otherwise cut to `offset` and positioned there. A file shorter than
/// `offset` cannot be continued.
async fn open_download_target(path: &Path, offset: u64) -> Result<tokio::fs::File> {
    use tokio::io::AsyncSeekExt;

    let failed = |e: std::io::Error| ProtocolError::TransferFailed(e.to_string());
    if offset == 0 {
        return tokio::fs::File::create(path).await.map_err(failed);
    }
    let mut file = tokio::fs::OpenOptions::new().write(true).open(path).await.map_err(failed)?;
    let len = file.metadata().await.map_err(failed)?.len();
    if len < offset {
        return Err(ProtocolError::TransferFailed(format!(
            "{} is shorter ({len} bytes) than offset {offset}",
            path.display()
        )));
    }
    file.set_len(offset).await.map_err(failed)?;
    file.seek(std::io::SeekFrom::Start(offset)).await.map_err(failed)?;
    Ok(file)
}

/// Opens the local source of an upload, positioned at `offset`, and returns
/// it with its size. A source shorter than `offset` cannot be continued.
async fn open_upload_source(path: &Path, offset: u64) -> Result<(tokio::fs::File, u64)> {
    use tokio::io::AsyncSeekExt;

    let failed = |e: std::io::Error| ProtocolError::TransferFailed(e.to_string());
    let mut file = tokio::fs::File::open(path).await.map_err(failed)?;
    let len = file.metadata().await.map_err(failed)?.len();
    if len < offset {
        return Err(ProtocolError::TransferFailed(format!(
            "offset {offset} beyond end of {} ({len} bytes)",
            path.display()
        )));
    }
    if offset > 0 {
        file.seek(std::io::SeekFrom::Start(offset)).await.map_err(failed)?;
    }
    Ok((file, len))
}

/// The core protocol trait. All file transfer protocols implement this.
///
/// To add a new protocol, implement this trait for your protocol struct.
/// The trait is object-safe and can be used as `Box<dyn Protocol>`.
#[async_trait]
pub trait Protocol: Send + Sync {
    /// Connect to the remote server. SFTP asks `verifier` about a server key
    /// that is not known; FTP and FTPS ignore it.
    async fn connect(&mut self, config: &ConnectionConfig, verifier: Arc<dyn HostKeyVerifier>) -> Result<()>;

    /// Disconnect from the remote server.
    async fn disconnect(&mut self) -> Result<()>;

    /// Check if currently connected.
    fn is_connected(&self) -> bool;

    /// List directory contents at the given path.
    async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>>;

    /// Get the current working directory.
    async fn get_current_dir(&self) -> Result<String>;

    /// Change the current working directory.
    async fn change_dir(&mut self, path: &str) -> Result<()>;

    /// Download a file from the remote server to a local path.
    ///
    /// `offset == 0` rewrites the local file. Otherwise the local file is
    /// continued from `offset` with the remote data from `offset` on, and
    /// progress starts at `offset`. Stops with `ProtocolError::Interrupted`
    /// when `control` asks for it.
    async fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()>;

    /// Upload a file from a local path to the remote server.
    ///
    /// Same offset and control semantics as `download`, with the remote file
    /// continued from `offset`.
    async fn upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()>;

    /// Create a directory on the remote server.
    async fn mkdir(&self, path: &str) -> Result<()>;

    /// Rename a file or directory on the remote server.
    async fn rename(&self, from: &str, to: &str) -> Result<()>;

    /// Delete a file on the remote server.
    async fn delete(&self, path: &str) -> Result<()>;

    /// Delete a directory on the remote server.
    async fn delete_dir(&self, path: &str) -> Result<()>;

    /// Change file permissions on the remote server.
    async fn chmod(&self, path: &str, mode: u32) -> Result<()>;

    /// Return the protocol type.
    fn protocol_type(&self) -> ProtocolType;
}

/// Create a protocol instance for the given type.
pub fn create_protocol(protocol_type: ProtocolType) -> Box<dyn Protocol> {
    match protocol_type {
        ProtocolType::Ftp | ProtocolType::Ftps => Box::new(ftp::FtpProtocol::new()),
        ProtocolType::Sftp => Box::new(sftp::SftpProtocol::new()),
    }
}
