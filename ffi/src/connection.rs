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

use cargo_core::connection::{runtime, ConnectionHandle};
use cargo_core::host_keys::AcceptAll;
use cargo_core::protocol::TransferControl;
use cargo_core::sites::SiteProfile;
use cargo_core::transfer::Selection;

use crate::{FfiDirection, FfiEntry, FfiError, FfiSelection, FfiSite, FfiTransferRequest};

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
    /// for key-file sites.
    #[uniffi::constructor]
    pub async fn connect(site: FfiSite, secret: Option<String>) -> Result<Arc<Self>, FfiError> {
        let config = SiteProfile::from(site).to_connection_config(secret);
        // Every server key is accepted until the host key dialog exists.
        let handle = ConnectionHandle::connect(config, Arc::new(AcceptAll)).await?;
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
