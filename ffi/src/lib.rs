// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Swift-facing bridge to `cargo-core`, generated with UniFFI.
//!
//! Every exported type mirrors a core type 1:1 under an `Ffi` name; the
//! conversions live next to the types. Async functions await
//! [`ConnectionHandle`](cargo_core::connection::ConnectionHandle) methods or
//! tasks on the core's tokio runtime, so they run on any foreign executor.
//!
//! - [`connection`]: [`FfiConnection`], remote file operations and expansion
//! - [`sites`]: [`FfiSite`] and `sites.json`
//! - [`queue`]: [`FfiTransferQueue`] with its observer and resolver traits
//! - [`local`]: local listings and helpers

use cargo_core::protocol::{ProtocolError, RemoteEntry};

mod connection;
mod local;
mod queue;
mod sites;

pub use connection::*;
pub use local::*;
pub use queue::*;
pub use sites::*;

uniffi::setup_scaffolding!("cargo_ffi");

/// Errors of all fallible calls, grouped by what the UI does with them.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    #[error("{0}")]
    Connection(String),
    #[error("{0}")]
    Authentication(String),
    #[error("{0}")]
    Io(String),
    #[error("{0}")]
    Other(String),
}

impl From<ProtocolError> for FfiError {
    fn from(e: ProtocolError) -> Self {
        match e {
            ProtocolError::ConnectionFailed(msg) => Self::Connection(msg),
            ProtocolError::NotConnected | ProtocolError::Timeout(_) => Self::Connection(e.to_string()),
            ProtocolError::AuthenticationFailed(msg) => Self::Authentication(msg),
            ProtocolError::Io(e) => Self::Io(e.to_string()),
            other => Self::Other(other.to_string()),
        }
    }
}

impl From<std::io::Error> for FfiError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// One entry of a remote or local directory listing.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Unix timestamp in seconds.
    pub modified: Option<i64>,
    /// Octal mode, e.g. `"644"`.
    pub permissions: Option<String>,
}

impl From<RemoteEntry> for FfiEntry {
    fn from(e: RemoteEntry) -> Self {
        Self {
            name: e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
            permissions: e.permissions,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;

    use cargo_core::connection::ConnectionHandle;
    use cargo_core::sites::SiteProfile;
    use cargo_core::testing::MemoryProtocol;

    use super::*;

    #[test]
    fn sites_roundtrip_through_ffi_types() {
        let auths = [
            FfiAuthKind::Password,
            FfiAuthKind::KeyFile { path: "/home/me/.ssh/id_ed25519".into() },
            FfiAuthKind::Agent,
        ];
        for auth in auths {
            let site = FfiSite {
                id: "id-1".into(),
                name: "Example".into(),
                protocol: FfiProtocol::Ftps,
                host: "example.org".into(),
                port: 990,
                username: "me".into(),
                auth: auth.clone(),
                local_dir: Some("/Users/me".into()),
                remote_dir: None,
                sync_browsing: true,
            };
            let profile = SiteProfile::from(site.clone());
            assert_eq!(FfiSite::from(profile), site, "{auth:?}");
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Event {
        Added(u64, String),
        Status(u64, FfiStatus),
    }

    struct Recorder {
        events: Mutex<Vec<Event>>,
        drained: Mutex<mpsc::Sender<FfiSummary>>,
    }

    impl FfiTransferObserver for Recorder {
        fn item_added(&self, id: u64, request: FfiTransferRequest) {
            self.events.lock().unwrap().push(Event::Added(id, request.filename));
        }
        fn status_changed(&self, id: u64, status: FfiStatus, _error: Option<String>) {
            self.events.lock().unwrap().push(Event::Status(id, status));
        }
        fn progress(&self, _id: u64, _bytes_transferred: u64, _total_bytes: Option<u64>) {}
        fn queue_drained(&self, summary: FfiSummary) {
            let _ = self.drained.lock().unwrap().send(summary);
        }
    }

    struct NoConflicts;

    #[async_trait::async_trait]
    impl FfiConflictResolver for NoConflicts {
        async fn resolve(&self, _filename: String) -> Option<FfiConflictAnswer> {
            None
        }
    }

    #[test]
    fn queue_reports_through_ffi_observer() {
        let local = std::env::temp_dir().join(format!("cargo-ffi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        let file = local.join("a.txt");
        std::fs::write(&file, b"hello").unwrap();

        let server = MemoryProtocol::new().with_dir("/srv");
        let sibling = server.handle();
        let handle = ConnectionHandle::from_protocol_with_factory(
            Box::new(server.handle()),
            "t@mem".into(),
            "/".into(),
            Arc::new(move || Box::new(sibling.handle())),
        );
        let connection = FfiConnection::from_handle(handle);
        let (tx, drained) = mpsc::channel();
        let observer = Arc::new(Recorder { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let queue = FfiTransferQueue::new(connection, observer.clone(), Arc::new(NoConflicts));

        let ids = queue.enqueue(vec![FfiTransferRequest {
            filename: "a.txt".into(),
            local_path: file.display().to_string(),
            remote_path: "/srv/a.txt".into(),
            direction: FfiDirection::Upload,
        }]);
        let summary = drained.recv_timeout(Duration::from_secs(10)).expect("queue drained");

        assert_eq!(ids.len(), 1);
        let id = ids[0];
        assert_eq!(
            *observer.events.lock().unwrap(),
            vec![
                Event::Added(id, "a.txt".into()),
                Event::Status(id, FfiStatus::Active),
                Event::Status(id, FfiStatus::Completed),
            ]
        );
        assert_eq!(summary.uploads_completed, 1);
        assert_eq!(server.file("/srv/a.txt").as_deref(), Some(&b"hello"[..]));
        assert!(!queue.is_running());
        assert_eq!(queue.clear_finished(), vec![id]);
        let _ = std::fs::remove_dir_all(&local);
    }
}
