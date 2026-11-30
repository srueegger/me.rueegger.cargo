// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::runtime::Runtime;
use tokio::sync::Mutex as TokioMutex;

use crate::host_keys::{AcceptAll, HostKeyVerifier};
use crate::protocol::{
    self, AuthMethod, ConnectionConfig, ProgressSender, Protocol, ProtocolError, RemoteEntry,
    TransferControl,
};

/// Builds another protocol instance for `ConnectionHandle::open_sibling`
/// when a handle has no `ConnectionConfig` (in-memory servers in tests).
pub type ProtocolFactory = Arc<dyn Fn() -> Box<dyn Protocol> + Send + Sync>;

/// Global tokio runtime shared across all connections and transfer queues.
pub fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| Runtime::new().expect("Failed to create tokio runtime"))
}

/// Bridges the async protocol layer (tokio) with a frontend's main loop.
///
/// All protocol operations are dispatched to the tokio runtime via `handle.spawn()`
/// and results are returned via `async_channel`, which is executor-agnostic and
/// works inside `glib::spawn_future_local()` or any other executor.
///
/// The handle is `Send + Sync`; the GTK app holds it as `Rc<ConnectionHandle>`.
///
/// Operations on one handle run one after another. A second connection to
/// the same server comes from [`ConnectionHandle::open_sibling`].
pub struct ConnectionHandle {
    protocol: Arc<TokioMutex<Box<dyn Protocol>>>,
    rt_handle: tokio::runtime::Handle,
    host_label: String,
    current_dir: Mutex<String>,
    /// Where the connection started, for siblings.
    initial_dir: String,
    /// What `open_sibling` connects with. The config holds the password or
    /// passphrase; it lives only in memory.
    config: Option<ConnectionConfig>,
    factory: Option<ProtocolFactory>,
    verifier: Arc<dyn HostKeyVerifier>,
}

impl ConnectionHandle {
    /// Connect to a remote server. Await it from the frontend's executor.
    /// `verifier` decides about SFTP server keys that are not known.
    pub async fn connect(
        config: ConnectionConfig,
        verifier: Arc<dyn HostKeyVerifier>,
    ) -> Result<Self, ProtocolError> {
        let rt = runtime();
        let handle = rt.handle().clone();

        let host_label = format!("{}@{}:{}", config.username, config.host, config.port);

        // Spawn the connect operation on the tokio runtime
        let (tx, rx) =
            async_channel::bounded::<Result<Box<dyn Protocol>, ProtocolError>>(1);

        let config_clone = config.clone();
        let verifier_clone = verifier.clone();
        handle.spawn(async move {
            let mut proto = protocol::create_protocol(config_clone.protocol);
            let result = proto.connect(&config_clone, verifier_clone).await.map(|()| proto);
            let _ = tx.send(result).await;
        });

        let proto = rx
            .recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))??;

        // Get initial working directory
        let proto_arc = Arc::new(TokioMutex::new(proto));
        let (dir_tx, dir_rx) =
            async_channel::bounded::<Result<String, ProtocolError>>(1);
        let proto_clone = proto_arc.clone();
        handle.spawn(async move {
            let result = proto_clone.lock().await.get_current_dir().await;
            let _ = dir_tx.send(result).await;
        });

        let initial_dir = dir_rx
            .recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))??;

        Ok(Self {
            protocol: proto_arc,
            rt_handle: handle,
            host_label,
            current_dir: Mutex::new(initial_dir.clone()),
            initial_dir,
            config: Some(config),
            factory: None,
            verifier,
        })
    }

    /// Wrap a protocol that is already connected, e.g. an in-memory server
    /// in tests or a connection a frontend established itself. Such a handle
    /// cannot open siblings (`open_sibling` fails with `NotConnected`).
    pub fn from_protocol(protocol: Box<dyn Protocol>, host_label: String, initial_dir: String) -> Self {
        Self::wrap(protocol, host_label, initial_dir, None)
    }

    /// Like `from_protocol`, with `factory` for `open_sibling`. The
    /// factory's protocols are connected with a placeholder config and a
    /// verifier that accepts every key, so they must not need either (an
    /// in-memory server does not).
    pub fn from_protocol_with_factory(
        protocol: Box<dyn Protocol>,
        host_label: String,
        initial_dir: String,
        factory: ProtocolFactory,
    ) -> Self {
        Self::wrap(protocol, host_label, initial_dir, Some(factory))
    }

    fn wrap(
        protocol: Box<dyn Protocol>,
        host_label: String,
        initial_dir: String,
        factory: Option<ProtocolFactory>,
    ) -> Self {
        Self {
            protocol: Arc::new(TokioMutex::new(protocol)),
            rt_handle: runtime().handle().clone(),
            host_label,
            current_dir: Mutex::new(initial_dir.clone()),
            initial_dir,
            config: None,
            factory,
            verifier: Arc::new(AcceptAll),
        }
    }

    /// Open a second connection to the same server: same config (or
    /// factory), same host key verifier, starting in the same folder as
    /// this one. The verifier is asked only about a key that is not stored
    /// yet, so a key this connection just confirmed is not asked about
    /// again.
    pub async fn open_sibling(&self) -> Result<ConnectionHandle, ProtocolError> {
        if let Some(config) = &self.config {
            return Self::connect(config.clone(), self.verifier.clone()).await;
        }
        let factory = self.factory.clone().ok_or(ProtocolError::NotConnected)?;
        let host = self.host_label.clone();
        let verifier = self.verifier.clone();
        let (tx, rx) = async_channel::bounded(1);
        let make = factory.clone();
        self.rt_handle.spawn(async move {
            let mut proto = make();
            let config = ConnectionConfig {
                protocol: proto.protocol_type(),
                host,
                port: 0,
                username: String::new(),
                auth: AuthMethod::Agent,
            };
            let result = proto.connect(&config, verifier).await.map(|()| proto);
            let _ = tx.send(result).await;
        });
        let proto = rx
            .recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))??;
        Ok(Self::wrap(proto, self.host_label.clone(), self.initial_dir.clone(), Some(factory)))
    }

    /// Whether the protocol still considers itself connected. A handle busy
    /// with an operation counts as connected.
    pub fn is_connected(&self) -> bool {
        match self.protocol.try_lock() {
            Ok(p) => p.is_connected(),
            Err(_) => true,
        }
    }

    /// List a remote directory.
    pub async fn list_dir(&self, path: &str) -> Result<Vec<RemoteEntry>, ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let path = path.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.list_dir(&path).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Disconnect from the remote server.
    pub async fn disconnect(&self) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.disconnect().await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Download a file from the remote server. `offset` and `control` as in
    /// `Protocol::download`.
    pub async fn download(
        &self,
        remote_path: &str,
        local_path: &Path,
        offset: u64,
        progress: Option<ProgressSender>,
        control: TransferControl,
    ) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let remote_path = remote_path.to_string();
        let local_path = local_path.to_path_buf();

        self.rt_handle.spawn(async move {
            let result = proto
                .lock()
                .await
                .download(&remote_path, &local_path, offset, progress, &control)
                .await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Upload a file to the remote server. `offset` and `control` as in
    /// `Protocol::upload`.
    pub async fn upload(
        &self,
        local_path: &Path,
        remote_path: &str,
        offset: u64,
        progress: Option<ProgressSender>,
        control: TransferControl,
    ) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let remote_path = remote_path.to_string();
        let local_path = local_path.to_path_buf();

        self.rt_handle.spawn(async move {
            let result = proto
                .lock()
                .await
                .upload(&local_path, &remote_path, offset, progress, &control)
                .await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Create a directory on the remote server.
    pub async fn mkdir(&self, path: &str) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let path = path.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.mkdir(&path).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Delete a file on the remote server.
    pub async fn delete(&self, path: &str) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let path = path.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.delete(&path).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Delete an empty directory on the remote server.
    pub async fn delete_dir(&self, path: &str) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let path = path.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.delete_dir(&path).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Recursively delete a directory and all its contents on the remote server.
    pub async fn delete_recursive(&self, path: &str) -> Result<(), ProtocolError> {
        let entries = self.list_dir(path).await?;
        for entry in entries {
            let child_path = if path.ends_with('/') {
                format!("{}{}", path, entry.name)
            } else {
                format!("{}/{}", path, entry.name)
            };
            if entry.is_dir {
                Box::pin(self.delete_recursive(&child_path)).await?;
            } else {
                self.delete(&child_path).await?;
            }
        }
        self.delete_dir(path).await
    }

    /// Rename a file or directory on the remote server.
    pub async fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let from = from.to_string();
        let to = to.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.rename(&from, &to).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Change file permissions on the remote server.
    pub async fn chmod(&self, path: &str, mode: u32) -> Result<(), ProtocolError> {
        let (tx, rx) = async_channel::bounded(1);
        let proto = self.protocol.clone();
        let path = path.to_string();

        self.rt_handle.spawn(async move {
            let result = proto.lock().await.chmod(&path, mode).await;
            let _ = tx.send(result).await;
        });

        rx.recv()
            .await
            .map_err(|_| ProtocolError::ConnectionFailed("Channel closed".into()))?
    }

    /// Recursively change permissions on a directory and all its contents.
    pub async fn chmod_recursive(&self, path: &str, mode: u32) -> Result<(), ProtocolError> {
        let entries = self.list_dir(path).await?;
        for entry in entries {
            let child_path = if path.ends_with('/') {
                format!("{}{}", path, entry.name)
            } else {
                format!("{}/{}", path, entry.name)
            };
            if entry.is_dir {
                Box::pin(self.chmod_recursive(&child_path, mode)).await?;
            } else {
                self.chmod(&child_path, mode).await?;
            }
        }
        self.chmod(path, mode).await
    }

    pub fn host_label(&self) -> &str {
        &self.host_label
    }

    pub fn current_dir(&self) -> String {
        self.current_dir.lock().unwrap().clone()
    }

    pub fn set_current_dir(&self, dir: String) {
        *self.current_dir.lock().unwrap() = dir;
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests {
    use super::*;
    use crate::protocol::Interruption;
    use crate::testing::MemoryProtocol;

    #[test]
    fn handle_passes_offset_and_control_through() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"0123456789", 100);
        let conn = ConnectionHandle::from_protocol(Box::new(server.handle()), "t@mem".into(), "/".into());
        let dir = std::env::temp_dir().join(format!("cargo-conn-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("a.txt");
        std::fs::write(&local, b"0123").unwrap();
        let rt = runtime();
        rt.block_on(conn.download("/srv/a.txt", &local, 4, None, TransferControl::new())).unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), b"0123456789");

        let control = TransferControl::new();
        control.cancel();
        let result = rt.block_on(conn.upload(&local, "/srv/b.txt", 0, None, control));
        assert!(matches!(result, Err(ProtocolError::Interrupted(Interruption::Cancel))), "{result:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
