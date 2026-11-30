// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use std::io::SeekFrom;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use russh::keys::*;
use russh_sftp::client::SftpSession;
use russh_sftp::client::fs::File;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;

use super::{
    AuthMethod, ConnectionConfig, INTERRUPT_CLEANUP_TIMEOUT, ProgressSender, ProgressThrottle,
    Protocol, ProtocolError, ProtocolType, RemoteEntry, Result, TransferControl,
    copy_with_control, open_download_target, open_upload_source,
};
use crate::host_keys::{self, HostKeyStatus, HostKeyVerifier, KnownHosts};

fn transfer_failed(e: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::TransferFailed(e.to_string())
}

/// Closes the remote file of an interrupted transfer. Pending writes are
/// confirmed first, so the server holds every byte that was sent. The SFTP
/// session stays usable; if the close takes too long, dropping the file
/// closes the handle without waiting.
async fn close_interrupted(mut file: File) {
    match tokio::time::timeout(INTERRUPT_CLEANUP_TIMEOUT, file.shutdown()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => log::warn!("Closing the interrupted SFTP file failed: {e}"),
        Err(_) => log::warn!("Closing the interrupted SFTP file timed out"),
    }
}

/// Checks the server key against `known_hosts` and asks the verifier about
/// unknown and changed keys.
struct SshHandler {
    host: String,
    port: u16,
    known_hosts: KnownHosts,
    verifier: Arc<dyn HostKeyVerifier>,
    /// Why the key was refused (rejected by the verifier, or revoked), so
    /// `connect` can tell this apart from other handshake failures.
    refused: Arc<std::sync::Mutex<Option<ProtocolError>>>,
}

impl russh::client::Handler for SshHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        // A host certificate is checked by the public key it contains; its
        // signing authority is not evaluated.
        let key = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(cert) => PublicKey::from(cert.public_key().clone()),
        };
        let status = self.known_hosts.check(&self.host, self.port, &key);
        match status {
            HostKeyStatus::Known => return Ok(true),
            HostKeyStatus::Revoked => {
                log::warn!("The server key of {} is revoked", self.host);
                *self.refused.lock().unwrap() = Some(ProtocolError::HostKeyRevoked);
                return Ok(false);
            }
            HostKeyStatus::Unknown | HostKeyStatus::Changed => {}
        }

        let shown = host_keys::fingerprint(&key);
        if !self.verifier.verify(&self.host, self.port, &shown, status.clone()).await {
            *self.refused.lock().unwrap() = Some(ProtocolError::HostKeyRejected);
            return Ok(false);
        }
        let stored = if status == HostKeyStatus::Changed {
            self.known_hosts.replace(&self.host, self.port, &key)
        } else {
            self.known_hosts.learn(&self.host, self.port, &key)
        };
        // The user trusted the key, so the connection goes on. If it could
        // not be stored, the user is asked again on the next connection.
        if let Err(e) = stored {
            log::warn!("Cannot store the server key of {}: {e}", self.host);
        }
        Ok(true)
    }
}

/// SFTP protocol implementation using russh and russh-sftp.
pub struct SftpProtocol {
    session: Option<Arc<Mutex<russh::client::Handle<SshHandler>>>>,
    sftp: Option<Arc<Mutex<SftpSession>>>,
    known_hosts: KnownHosts,
}

impl SftpProtocol {
    /// Checks server keys against the default `known_hosts` files.
    pub fn new() -> Self {
        Self::with_known_hosts(KnownHosts::default_paths())
    }

    pub fn with_known_hosts(known_hosts: KnownHosts) -> Self {
        Self {
            session: None,
            sftp: None,
            known_hosts,
        }
    }

    fn sftp(&self) -> Result<Arc<Mutex<SftpSession>>> {
        self.sftp
            .clone()
            .ok_or(ProtocolError::NotConnected)
    }
}

#[async_trait]
impl Protocol for SftpProtocol {
    async fn connect(&mut self, config: &ConnectionConfig, verifier: Arc<dyn HostKeyVerifier>) -> Result<()> {
        let ssh_config = Arc::new(russh::client::Config::default());
        let refused = Arc::new(std::sync::Mutex::new(None));
        let handler = SshHandler {
            host: config.host.clone(),
            port: config.port,
            known_hosts: self.known_hosts.clone(),
            verifier,
            refused: refused.clone(),
        };

        let mut session = russh::client::connect(ssh_config, config.address(), handler)
            .await
            .map_err(|e| {
                refused
                    .lock()
                    .unwrap()
                    .take()
                    .unwrap_or_else(|| ProtocolError::ConnectionFailed(e.to_string()))
            })?;

        // Authenticate based on method
        let authenticated = match &config.auth {
            AuthMethod::Password(password) => session
                .authenticate_password(&config.username, password)
                .await
                .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?,

            AuthMethod::KeyFile { path, passphrase } => {
                let key_pair = load_secret_key(path, passphrase.as_deref())
                    .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?;

                let best_hash = session
                    .best_supported_rsa_hash()
                    .await
                    .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?
                    .flatten();

                session
                    .authenticate_publickey(
                        &config.username,
                        PrivateKeyWithHashAlg::new(Arc::new(key_pair), best_hash),
                    )
                    .await
                    .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?
            }

            AuthMethod::Agent => {
                let mut agent =
                    russh::keys::agent::client::AgentClient::connect_env()
                        .await
                        .map_err(|e| {
                            ProtocolError::AuthenticationFailed(format!(
                                "SSH agent not available: {}",
                                e
                            ))
                        })?;

                let identities = agent.request_identities().await.map_err(|e| {
                    ProtocolError::AuthenticationFailed(format!(
                        "Failed to get agent identities: {}",
                        e
                    ))
                })?;

                let mut auth_success = false;
                for identity in identities {
                    let hash_alg = session
                        .best_supported_rsa_hash()
                        .await
                        .map_err(|e| ProtocolError::AuthenticationFailed(e.to_string()))?
                        .flatten();

                    match session
                        .authenticate_publickey_with(
                            &config.username,
                            identity.public_key().into_owned(),
                            hash_alg,
                            &mut agent,
                        )
                        .await
                    {
                        Ok(result) => {
                            if result.success() {
                                auth_success = true;
                                break;
                            }
                        }
                        Err(_) => {
                            continue;
                        }
                    }
                }

                if !auth_success {
                    return Err(ProtocolError::AuthenticationFailed(
                        "No agent key accepted".to_string(),
                    ));
                }

                russh::client::AuthResult::Success
            }
        };

        if !matches!(&config.auth, AuthMethod::Agent) && !authenticated.success() {
            return Err(ProtocolError::AuthenticationFailed(
                "Authentication rejected by server".to_string(),
            ));
        }

        // Open SFTP subsystem
        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|e| ProtocolError::ConnectionFailed(e.to_string()))?;

        self.session = Some(Arc::new(Mutex::new(session)));
        self.sftp = Some(Arc::new(Mutex::new(sftp)));

        Ok(())
    }

    async fn disconnect(&mut self) -> Result<()> {
        if let Some(sftp) = self.sftp.take() {
            let sftp = sftp.lock().await;
            let _ = sftp.close().await;
        }

        if let Some(session) = self.session.take() {
            let session = session.lock().await;
            let _ = session
                .disconnect(russh::Disconnect::ByApplication, "", "")
                .await;
        }

        Ok(())
    }

    fn is_connected(&self) -> bool {
        self.sftp.is_some()
    }

    async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        let entries = sftp
            .read_dir(path)
            .await
            .map_err(|e| ProtocolError::ListFailed(e.to_string()))?;

        let result = entries
            .into_iter()
            .filter(|e| {
                let name = e.file_name();
                name != "." && name != ".."
            })
            .map(|entry| {
                let metadata = entry.metadata();
                RemoteEntry {
                    name: entry.file_name(),
                    is_dir: metadata.is_dir(),
                    size: metadata.size.unwrap_or(0),
                    modified: metadata.mtime.map(|t| t as i64),
                    permissions: metadata.permissions.map(|p| format!("{:o}", p & 0o7777)),
                    owner: metadata.uid.map(|u| u.to_string()),
                }
            })
            .collect();

        Ok(result)
    }

    async fn get_current_dir(&self) -> Result<String> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        sftp.canonicalize(".")
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn change_dir(&mut self, _path: &str) -> Result<()> {
        // SFTP doesn't have a native cwd concept like FTP.
        // We track it logically in the file panel.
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
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        // Get file size for progress
        let total_bytes = sftp
            .metadata(remote_path)
            .await
            .ok()
            .and_then(|m| m.size);
        if let Some(total) = total_bytes.filter(|&total| offset > total) {
            return Err(ProtocolError::TransferFailed(format!(
                "offset {offset} beyond end of {remote_path} ({total} bytes)"
            )));
        }

        let mut remote_file = sftp
            .open(remote_path)
            .await
            .map_err(transfer_failed)?;
        if offset > 0 {
            remote_file
                .seek(SeekFrom::Start(offset))
                .await
                .map_err(transfer_failed)?;
        }

        let mut local_file = open_download_target(local_path, offset).await?;

        let mut throttle = ProgressThrottle::new(progress, total_bytes);
        let copied =
            copy_with_control(&mut remote_file, &mut local_file, offset, &mut throttle, control)
                .await;

        // tokio writes in the background; without flush the file may still
        // be incomplete when we return, and a failed last write would go
        // unnoticed. A partial file left by a pause must be complete too.
        let flushed = local_file.flush().await.map_err(transfer_failed);

        match copied {
            Ok(done) => {
                flushed?;
                remote_file.shutdown().await.map_err(transfer_failed)?;
                throttle.finish(done);
                Ok(())
            }
            Err(e) => {
                if matches!(e, ProtocolError::Interrupted(_)) {
                    close_interrupted(remote_file).await;
                }
                flushed?;
                Err(e)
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
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        let (mut local_file, total_bytes) = open_upload_source(local_path, offset).await?;

        // Only a fresh upload truncates; a resumed one keeps the first
        // `offset` bytes already on the server.
        let flags = if offset == 0 {
            OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE
        } else {
            OpenFlags::CREATE | OpenFlags::WRITE
        };
        let mut remote_file = sftp
            .open_with_flags(remote_path, flags)
            .await
            .map_err(transfer_failed)?;

        if offset > 0 {
            let size = remote_file
                .metadata()
                .await
                .map_err(transfer_failed)?
                .size;
            match size {
                Some(size) if size == offset => {}
                Some(size) if size > offset => {
                    // Cut what lies beyond the offset, so no stale tail stays.
                    let attrs = FileAttributes {
                        size: Some(offset),
                        ..FileAttributes::empty()
                    };
                    remote_file
                        .set_metadata(attrs)
                        .await
                        .map_err(transfer_failed)?;
                }
                size => {
                    return Err(ProtocolError::TransferFailed(format!(
                        "{remote_path} is shorter ({} bytes) than offset {offset}",
                        size.map_or_else(|| "unknown".to_string(), |s| s.to_string())
                    )));
                }
            }
            remote_file
                .seek(SeekFrom::Start(offset))
                .await
                .map_err(transfer_failed)?;
        }

        let mut throttle = ProgressThrottle::new(progress, Some(total_bytes));
        match copy_with_control(&mut local_file, &mut remote_file, offset, &mut throttle, control)
            .await
        {
            Ok(done) => {
                remote_file.flush().await.map_err(transfer_failed)?;
                remote_file.shutdown().await.map_err(transfer_failed)?;
                throttle.finish(done);
                Ok(())
            }
            Err(e) => {
                if matches!(e, ProtocolError::Interrupted(_)) {
                    close_interrupted(remote_file).await;
                }
                Err(e)
            }
        }
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        sftp.create_dir(path)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        sftp.rename(from, to)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn delete(&self, path: &str) -> Result<()> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        sftp.remove_file(path)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn delete_dir(&self, path: &str) -> Result<()> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        sftp.remove_dir(path)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    async fn chmod(&self, path: &str, mode: u32) -> Result<()> {
        let sftp = self.sftp()?;
        let sftp = sftp.lock().await;

        let mut attrs = sftp
            .metadata(path)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))?;
        attrs.permissions = Some(mode);
        sftp.set_metadata(path, attrs)
            .await
            .map_err(|e| ProtocolError::FileOperation(e.to_string()))
    }

    fn protocol_type(&self) -> ProtocolType {
        ProtocolType::Sftp
    }
}
