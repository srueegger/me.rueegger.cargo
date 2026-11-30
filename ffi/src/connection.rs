// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! A connection to one server.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use cargo_core::connection::{runtime, ConnectionHandle};
use cargo_core::host_keys::{HostKey, HostKeyStatus, HostKeyVerifier};
use cargo_core::protocol::TransferControl;
use cargo_core::sites::SiteProfile;
use cargo_core::transfer::Selection;

use crate::{FfiDirection, FfiEntry, FfiError, FfiSelection, FfiSite, FfiTransferRequest};

/// Asks the user whether to trust a server key, like [`HostKeyVerifier`].
///
/// Called only for a key that is not stored yet (`changed == false`) or that
/// differs from the stored one (`changed == true`). `true` trusts the key and
/// stores it. A revoked key is refused by the core without asking.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait FfiHostKeyVerifier: Send + Sync {
    async fn verify(&self, host: String, port: u16, key_type: String, fingerprint: String, changed: bool) -> bool;
}

/// How long the user may take to answer a host key question. Matches
/// OpenSSH's default `LoginGraceTime`: the server drops the handshake after
/// that anyway. The answer then is "do not trust".
pub(crate) const HOST_KEY_ANSWER_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) struct HostKeyBridge {
    verifier: Arc<dyn FfiHostKeyVerifier>,
    timeout: Duration,
}

impl HostKeyBridge {
    pub(crate) fn new(verifier: Arc<dyn FfiHostKeyVerifier>) -> Self {
        Self::with_timeout(verifier, HOST_KEY_ANSWER_TIMEOUT)
    }

    pub(crate) fn with_timeout(verifier: Arc<dyn FfiHostKeyVerifier>, timeout: Duration) -> Self {
        Self { verifier, timeout }
    }
}

#[async_trait::async_trait]
impl HostKeyVerifier for HostKeyBridge {
    async fn verify(&self, host: &str, port: u16, key: &HostKey, status: HostKeyStatus) -> bool {
        let changed = match status {
            HostKeyStatus::Unknown => false,
            HostKeyStatus::Changed => true,
            // The core already trusts a known key and refuses a revoked one
            // without asking; never trust either here.
            HostKeyStatus::Known | HostKeyStatus::Revoked => return status == HostKeyStatus::Known,
        };
        // Fail closed: no answer in time, a panic or a dropped callback
        // (the task ends with a `JoinError`) all mean "do not trust". The
        // foreign call runs in its own task, so a panic is contained there.
        let verifier = self.verifier.clone();
        let (host, key_type, fingerprint) = (host.to_string(), key.key_type.clone(), key.fingerprint.clone());
        let timeout = self.timeout;
        let task = runtime().spawn(async move {
            tokio::time::timeout(timeout, verifier.verify(host, port, key_type, fingerprint, changed)).await
        });
        matches!(task.await, Ok(Ok(true)))
    }
}

/// Remote file operations on a [`ConnectionHandle`].
#[derive(uniffi::Object)]
pub struct FfiConnection {
    handle: Arc<ConnectionHandle>,
}

impl FfiConnection {
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn from_handle(handle: ConnectionHandle) -> Arc<Self> {
        Arc::new(Self { handle: Arc::new(handle) })
    }

    pub(crate) fn handle(&self) -> &Arc<ConnectionHandle> {
        &self.handle
    }
}

#[uniffi::export]
impl FfiConnection {
    /// Connect to `site`. `secret` is the password, or the key passphrase
    /// for key-file sites. `verifier` decides about unknown and changed
    /// server keys; also for the queue's later connections.
    #[uniffi::constructor]
    pub async fn connect(
        site: FfiSite,
        secret: Option<String>,
        verifier: Arc<dyn FfiHostKeyVerifier>,
    ) -> Result<Arc<Self>, FfiError> {
        let config = SiteProfile::from(site).to_connection_config(secret);
        let handle = ConnectionHandle::connect(config, Arc::new(HostKeyBridge::new(verifier))).await?;
        Ok(Arc::new(Self { handle: Arc::new(handle) }))
    }

    pub async fn list_dir(&self, path: String) -> Result<Vec<FfiEntry>, FfiError> {
        let entries = self.handle.list_dir(&path).await?;
        Ok(entries.into_iter().map(FfiEntry::from).collect())
    }

    pub async fn mkdir(&self, path: String) -> Result<(), FfiError> {
        Ok(self.handle.mkdir(&path).await?)
    }

    pub async fn rename(&self, from: String, to: String) -> Result<(), FfiError> {
        Ok(self.handle.rename(&from, &to).await?)
    }

    /// Delete a file.
    pub async fn delete(&self, path: String) -> Result<(), FfiError> {
        Ok(self.handle.delete(&path).await?)
    }

    /// Delete a directory with everything in it.
    pub async fn delete_recursive(&self, path: String) -> Result<(), FfiError> {
        Ok(self.handle.delete_recursive(&path).await?)
    }

    pub async fn chmod(&self, path: String, mode: u32) -> Result<(), FfiError> {
        Ok(self.handle.chmod(&path, mode).await?)
    }

    pub async fn chmod_recursive(&self, path: String, mode: u32) -> Result<(), FfiError> {
        Ok(self.handle.chmod_recursive(&path, mode).await?)
    }

    /// Download one file without progress reports (e.g. for Quick Look).
    pub async fn download(&self, remote: String, local: String) -> Result<(), FfiError> {
        Ok(self.handle.download(&remote, Path::new(&local), 0, None, TransferControl::new()).await?)
    }

    pub async fn disconnect(&self) -> Result<(), FfiError> {
        Ok(self.handle.disconnect().await?)
    }

    pub fn current_dir(&self) -> String {
        self.handle.current_dir()
    }

    /// `user@host:port`.
    pub fn host_label(&self) -> String {
        self.handle.host_label().to_string()
    }

    /// Turn a selection into one request per file, walking folders and
    /// creating the destination folders.
    pub async fn expand(
        &self,
        selection: Vec<FfiSelection>,
        local_dir: String,
        remote_dir: String,
        direction: FfiDirection,
    ) -> Vec<FfiTransferRequest> {
        let handle = self.handle.clone();
        let selection: Vec<Selection> = selection.into_iter().map(Into::into).collect();
        // The local side walks the file system: keep that off the caller's thread.
        let task = runtime().spawn(async move {
            cargo_core::transfer::expand(
                &handle,
                &selection,
                Path::new(&local_dir),
                &remote_dir,
                direction.into(),
            )
            .await
        });
        match task.await {
            Ok(requests) => requests.into_iter().map(FfiTransferRequest::from).collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// An empty in-memory server with the folder `/srv`, for the Swift tests.
#[cfg(feature = "test-support")]
#[uniffi::export]
pub fn test_memory_connection() -> Arc<FfiConnection> {
    let server = cargo_core::testing::MemoryProtocol::new().with_dir("/srv");
    // The transfer queue opens its own connection to the same server.
    let sibling = server.handle();
    FfiConnection::from_handle(ConnectionHandle::from_protocol_with_factory(
        Box::new(server),
        "test@memory".into(),
        "/".into(),
        Arc::new(move || Box::new(sibling.handle())),
    ))
}
