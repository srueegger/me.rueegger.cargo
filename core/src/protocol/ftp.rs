// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;

use super::{
    AuthMethod, ConnectionConfig, INTERRUPT_CLEANUP_TIMEOUT, ProgressSender, ProgressThrottle, Protocol,
    ProtocolError, ProtocolType, RemoteEntry, Result, TransferControl, copy_with_control,
    open_download_target, open_upload_source,
};
use crate::host_keys::HostKeyVerifier;

/// Wrapper to handle both plain FTP and FTPS (TLS) connections.
/// Both variants share the same suppaftp API but differ in the
/// underlying stream type.
enum FtpStream {
    Plain(suppaftp::tokio::AsyncFtpStream),
    Secure(suppaftp::tokio::AsyncRustlsFtpStream),
}

/// Dispatch an async method call on both FTP stream variants.
/// Works for methods that return the same concrete type.
macro_rules! ftp_call {
    ($stream:expr, $method:ident ( $($arg:expr),* $(,)? )) => {
        match $stream {
            FtpStream::Plain(s) => s.$method($($arg),*).await,
            FtpStream::Secure(s) => s.$method($($arg),*).await,
        }
    };
}

fn transfer_failed(e: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::TransferFailed(e.to_string())
}

/// A 5xx reply to a transfer command. suppaftp sends `REST` together with
/// `RETR`/`APPE`, so a refused resume cannot be told apart from other
/// permanent failures.
fn is_permanent_failure(error: &suppaftp::FtpError) -> bool {
    matches!(error, suppaftp::FtpError::UnexpectedResponse(r) if (500..600).contains(&r.status.code()))
}

/// Ends an interrupted transfer by closing the data connection and reading
/// the server's reply to it (226, or a 4xx/5xx for the broken-off transfer),
/// so that the control connection is in step for the next command.
///
/// `ABOR` (suppaftp's `abort`) is not used: vsftpd in its default setup
/// (`async_abor_enable=NO`) reads `ABOR` only after the transfer has ended and
/// then sends an extra "225 No transfer to ABOR", which the next command
/// would take as its reply.
///
/// If no reply arrives in time or the control connection fails, the
/// connection is marked as broken: it reports itself as disconnected and the
/// caller connects again.
macro_rules! ftp_close_interrupted {
    ($stream:expr, $broken:expr) => {{
        match tokio::time::timeout(INTERRUPT_CLEANUP_TIMEOUT, $stream.finish()).await {
            Ok(Ok(())) => {}
            // A reply was read, the control connection is in step.
            Ok(Err(suppaftp::FtpError::UnexpectedResponse(reply))) => {
                log::debug!("Interrupted FTP transfer ended with {reply}");
            }
            Ok(Err(e)) => {
                log::warn!("Ending the interrupted FTP transfer failed, dropping the connection: {e}");
                $broken.store(true, Ordering::SeqCst);
            }
            Err(_) => {
                log::warn!("Ending the interrupted FTP transfer timed out, dropping the connection");
                $broken.store(true, Ordering::SeqCst);
            }
        }
    }};
}

/// Download implementation macro. Used in both Plain and Secure match arms
/// because `retr_as_stream` returns a type-parameterized `TransferStream<T>`.
macro_rules! ftp_download_impl {
    ($ftp:expr, $remote_path:expr, $local_path:expr, $offset:expr, $progress:expr, $control:expr, $broken:expr) => {{
        let total_bytes = $ftp.size($remote_path).await.ok().map(|s| s as u64);
        // Servers accept REST past the end and send nothing, which would cut
        // the local file to `offset` and report success.
        if let Some(total) = total_bytes.filter(|&total| $offset > total) {
            return Err(ProtocolError::TransferFailed(format!(
                "offset {} beyond end of {} ({total} bytes)",
                $offset, $remote_path
            )));
        }

        // The local file is only touched once the server has accepted RETR,
        // so a failed attempt keeps the partial file.
        let mut offset: u64 = $offset;
        let mut reader = loop {
            if offset > 0 {
                $ftp.resume_transfer(offset as usize).await.map_err(transfer_failed)?;
            }
            match $ftp.retr_as_stream($remote_path).await {
                Ok(reader) => break reader,
                Err(e) if offset > 0 && is_permanent_failure(&e) => {
                    log::warn!("Server refused to resume {} at {offset}, starting over: {e}", $remote_path);
                    offset = 0;
                }
                Err(e) => return Err(transfer_failed(e)),
            }
        };

        let mut file = match open_download_target($local_path, offset).await {
            Ok(file) => file,
            Err(e) => {
                ftp_close_interrupted!(reader, $broken);
                return Err(e);
            }
        };

        let mut throttle = ProgressThrottle::new($progress, total_bytes);
        let copied = copy_with_control(&mut reader, &mut file, offset, &mut throttle, $control).await;

        // tokio writes in the background; without flush the file may still
        // be incomplete when we return, and a failed last write would go
        // unnoticed. A partial file left by a pause must be complete too.
        let flushed = file.flush().await.map_err(transfer_failed);

        match copied {
            Ok(done) => {
                flushed?;
                reader.finish().await.map_err(transfer_failed)?;
                throttle.finish(done);
                Ok(())
            }
            Err(ProtocolError::Interrupted(interruption)) => {
                ftp_close_interrupted!(reader, $broken);
                flushed?;
                Err(ProtocolError::Interrupted(interruption))
            }
            // Dropping the stream leaves the server's reply for the next command.
            Err(e) => Err(e),
        }
    }};
}

/// Upload implementation macro. Used in both Plain and Secure match arms
/// because `put_with_stream` returns a type-parameterized `TransferStream<T>`.
macro_rules! ftp_upload_impl {
    ($ftp:expr, $local_path:expr, $remote_path:expr, $offset:expr, $progress:expr, $control:expr, $broken:expr) => {{
        let mut offset: u64 = $offset;
        if offset > 0 {
            // APPE continues at the end of the remote file, which therefore
            // has to be exactly `offset` bytes long.
            match $ftp.size($remote_path).await {
                Ok(size) if size as u64 == offset => {}
                Ok(size) => {
                    return Err(ProtocolError::TransferFailed(format!(
                        "{} is {size} bytes long, cannot continue at {offset}",
                        $remote_path
                    )));
                }
                Err(e) => {
                    log::warn!("Cannot check the size of {}, starting over: {e}", $remote_path);
                    offset = 0;
                }
            }
        }

        let (mut file, total_bytes) = open_upload_source($local_path, offset).await?;

        let mut writer = loop {
            let opened = if offset > 0 {
                $ftp.append_with_stream($remote_path).await
            } else {
                $ftp.put_with_stream($remote_path).await
            };
            match opened {
                Ok(writer) => break writer,
                Err(e) if offset > 0 && is_permanent_failure(&e) => {
                    log::warn!("Server refused to append to {}, starting over: {e}", $remote_path);
                    offset = 0;
                    file.seek(std::io::SeekFrom::Start(0)).await.map_err(transfer_failed)?;
                }
                Err(e) => return Err(transfer_failed(e)),
            }
        };

        let mut throttle = ProgressThrottle::new($progress, Some(total_bytes));
        match copy_with_control(&mut file, &mut writer, offset, &mut throttle, $control).await {
            Ok(done) => {
                writer.finish().await.map_err(transfer_failed)?;
                throttle.finish(done);
                Ok(())
            }
            Err(ProtocolError::Interrupted(interruption)) => {
                ftp_close_interrupted!(writer, $broken);
                Err(ProtocolError::Interrupted(interruption))
            }
            // Dropping the stream leaves the server's reply for the next command.
            Err(e) => Err(e),
        }
    }};
}

/// Trust anchors for FTPS: the system certificate store (in the Flatpak the
/// one shipped with the GNOME runtime). Certificates that fail to parse are
/// skipped; an empty store makes every FTPS connection fail with
/// "UnknownIssuer", so that case is logged.
fn system_root_store() -> suppaftp::tokio_rustls::rustls::RootCertStore {
    let mut store = suppaftp::tokio_rustls::rustls::RootCertStore::empty();
    let result = rustls_native_certs::load_native_certs();
    for error in &result.errors {
        log::warn!("Loading system certificates: {error}");
    }
    let (added, ignored) = store.add_parsable_certificates(result.certs);
    if ignored > 0 {
        log::warn!("Ignored {ignored} unparsable system certificates");
    }
    if added == 0 {
        log::error!("No system certificates found; FTPS servers cannot be verified");
    }
    store
}

/// FTP/FTPS protocol implementation using suppaftp.
pub struct FtpProtocol {
    stream: Option<Arc<Mutex<FtpStream>>>,
    protocol_type: ProtocolType,
    /// Set when an interrupted transfer could not be aborted cleanly: the
    /// control connection may be out of step, so it is no longer used.
    broken: AtomicBool,
}

impl FtpProtocol {
    pub fn new() -> Self {
        Self {
            stream: None,
            protocol_type: ProtocolType::Ftp,
            broken: AtomicBool::new(false),
        }
    }

    fn stream(&self) -> Result<Arc<Mutex<FtpStream>>> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(ProtocolError::NotConnected);
        }
        self.stream
            .clone()
            .ok_or(ProtocolError::NotConnected)
    }
}

#[async_trait]
impl Protocol for FtpProtocol {
    async fn connect(&mut self, config: &ConnectionConfig, _verifier: Arc<dyn HostKeyVerifier>) -> Result<()> {
        let address = config.address();

        let mut stream = if config.protocol == ProtocolType::Ftps {
            // For FTPS: create a rustls-typed stream and upgrade to TLS
            let ftp = suppaftp::tokio::AsyncRustlsFtpStream::connect(&address)
                .await
                .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

            let tls_config = suppaftp::tokio_rustls::rustls::ClientConfig::builder()
                .with_root_certificates(system_root_store())
                .with_no_client_auth();
            let tls_connector =
                suppaftp::tokio_rustls::TlsConnector::from(Arc::new(tls_config));
            let connector =
                suppaftp::tokio::AsyncRustlsConnector::from(tls_connector);

            let secure = ftp
                .into_secure(connector, &config.host)
                .await
                .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

            FtpStream::Secure(secure)
        } else {
            // Plain FTP
            let ftp = suppaftp::tokio::AsyncFtpStream::connect(&address)
                .await
                .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;
            FtpStream::Plain(ftp)
        };

        // Authenticate
        let password = match &config.auth {
            AuthMethod::Password(pw) => pw.clone(),
            _ => String::new(),
        };

        ftp_call!(&mut stream, login(&config.username, &password))
            .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?;

        // Set binary transfer mode
        ftp_call!(&mut stream, transfer_type(suppaftp::types::FileType::Binary))
            .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

        self.protocol_type = config.protocol;
        self.stream = Some(Arc::new(Mutex::new(stream)));
        self.broken.store(false, Ordering::SeqCst);
        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        if let Some(stream) = self.stream.take() {
            // QUIT on a connection out of step could wait for a reply that
            // never comes; dropping it closes the socket.
            if !self.broken.swap(false, Ordering::SeqCst) {
                let mut ftp = stream.lock().await;
                let _ = ftp_call!(&mut *ftp, quit());
            }
        }
        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.stream.is_some() && !self.broken.load(Ordering::SeqCst)
    }

    async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        let path_arg = if path.is_empty() { None } else { Some(path) };

        let listing = ftp_call!(&mut *ftp, list(path_arg))
            .map_err(|e| ProtocolError::ListFailed(e.to_string()))?;

        let entries = listing
            .iter()
            .filter_map(|line| parse_ftp_list_entry(line))
            .collect();

        Ok(entries)
    }

    async fn get_current_dir(&self) -> Result<String> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, pwd())
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn change_dir(&mut self, path: &str) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, cwd(path))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;
        let broken = &self.broken;

        match &mut *ftp {
            FtpStream::Plain(s) => {
                ftp_download_impl!(s, remote_path, local_path, offset, progress, control, broken)
            }
            FtpStream::Secure(s) => {
                ftp_download_impl!(s, remote_path, local_path, offset, progress, control, broken)
            }
        }
    }

    async fn upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        offset: u64,
        progress: Option<ProgressSender>,
        control: &TransferControl,
    ) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;
        let broken = &self.broken;

        match &mut *ftp {
            FtpStream::Plain(s) => {
                ftp_upload_impl!(s, local_path, remote_path, offset, progress, control, broken)
            }
            FtpStream::Secure(s) => {
                ftp_upload_impl!(s, local_path, remote_path, offset, progress, control, broken)
            }
        }
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, mkdir(path))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))?;
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, rename(from, to))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, rm(path))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn delete_dir(&self, path: &str) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        ftp_call!(&mut *ftp, rmdir(path))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))?;
        Ok(())
    }

    async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        let stream = self.stream()?;
        let mut ftp = stream.lock().await;

        let cmd = format!("CHMOD {:o} {}", mode, path);
        ftp_call!(&mut *ftp, site(cmd))
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))?;
        Ok(())
    }

    fn protocol_type(&self) -> ProtocolType {
        self.protocol_type
    }
}

/// Parse a single line from FTP LIST output into a RemoteEntry.
///
/// Handles standard Unix-style listings like:
/// `drwxr-xr-x  2 user group  4096 Feb 23 10:30 dirname`
/// `-rw-r--r--  1 user group 12345 Feb 23 10:30 filename.txt`
fn parse_ftp_list_entry(line: &str) -> Option<RemoteEntry> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }

    // Skip total line
    if line.starts_with("total ") {
        return None;
    }

    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() < 9 {
        // Try simple name-only fallback
        return Some(RemoteEntry {
            name: line.to_string(),
            is_dir: false,
            size: 0,
            modified: None,
            permissions: None,
            owner: None,
        });
    }

    let permissions = parts[0];
    let is_dir = permissions.starts_with('d');
    let owner = Some(parts[2].to_string());
    let size = parts[4].parse::<u64>().unwrap_or(0);
    let name = parts[8..].join(" ");

    // Skip . and .. entries
    if name == "." || name == ".." {
        return None;
    }

    Some(RemoteEntry {
        name,
        is_dir,
        size,
        modified: None,
        permissions: Some(permissions.to_string()),
        owner,
    })
}
