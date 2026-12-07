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
//! - [`edit`]: [`FfiEditSessions`] for editing remote files
//! - [`local`]: local listings and helpers

use cargo_core::protocol::{ProtocolError, RemoteEntry};

mod connection;
mod edit;
mod local;
mod queue;
mod sites;

pub use connection::*;
pub use edit::*;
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
    /// The user refused the server's host key.
    #[error("{0}")]
    HostKeyRejected(String),
    /// The server's key is listed as revoked in `known_hosts`.
    #[error("{0}")]
    HostKeyRevoked(String),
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
            ProtocolError::HostKeyRejected => Self::HostKeyRejected(e.to_string()),
            ProtocolError::HostKeyRevoked => Self::HostKeyRevoked(e.to_string()),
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
        Removed(u64),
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
        fn progress(&self, _id: u64, _bytes_transferred: u64, _total_bytes: Option<u64>, _bytes_per_second: Option<u64>) {}
        fn item_removed(&self, id: u64) {
            self.events.lock().unwrap().push(Event::Removed(id));
        }
        fn queue_drained(&self, summary: FfiSummary) {
            let _ = self.drained.lock().unwrap().send(summary);
        }
    }

    struct NoConflicts;

    #[async_trait::async_trait]
    impl FfiConflictResolver for NoConflicts {
        async fn resolve(&self, _filename: String, _source_size: u64, _dest_size: Option<u64>) -> Option<FfiConflictAnswer> {
            None
        }
    }

    #[test]
    fn overwritten_file_removed_note_is_the_core_token() {
        assert_eq!(crate::queue::overwritten_file_removed_note(), cargo_core::transfer::OVERWRITTEN_FILE_REMOVED);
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
        let queue = FfiTransferQueue::new(connection, observer.clone(), Arc::new(NoConflicts), None);

        let ids = queue.enqueue(vec![FfiTransferRequest {
            filename: "a.txt".into(),
            local_path: file.display().to_string(),
            remote_path: "/srv/a.txt".into(),
            direction: FfiDirection::Upload,
            overwrite: None,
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

    /// Resolver that blocks the first conflict until released and records what it was asked.
    struct GatedResolver {
        release: Mutex<mpsc::Receiver<FfiConflictAction>>,
        asked: Mutex<Vec<(String, u64, Option<u64>)>>,
    }

    #[async_trait::async_trait]
    impl FfiConflictResolver for GatedResolver {
        async fn resolve(&self, filename: String, source_size: u64, dest_size: Option<u64>) -> Option<FfiConflictAnswer> {
            self.asked.lock().unwrap().push((filename, source_size, dest_size));
            let action = self.release.lock().unwrap().recv_timeout(Duration::from_secs(10)).ok()?;
            Some(FfiConflictAnswer { action, apply_to_queue: false })
        }
    }

    fn memory_connection(server: &MemoryProtocol) -> Arc<FfiConnection> {
        let sibling = server.handle();
        FfiConnection::from_handle(ConnectionHandle::from_protocol_with_factory(
            Box::new(server.handle()),
            "t@mem".into(),
            "/".into(),
            Arc::new(move || Box::new(sibling.handle())),
        ))
    }

    fn wait_for(mut condition: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !condition() {
            assert!(std::time::Instant::now() < deadline, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn upload(local: &std::path::Path, name: &str, contents: &[u8]) -> FfiTransferRequest {
        let path = local.join(name);
        std::fs::write(&path, contents).unwrap();
        FfiTransferRequest {
            filename: name.into(),
            local_path: path.display().to_string(),
            remote_path: format!("/srv/{name}"),
            direction: FfiDirection::Upload,
            overwrite: None,
        }
    }

    #[test]
    fn ffi_pause_resume_cancel() {
        let local = std::env::temp_dir().join(format!("cargo-ffi-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&local).unwrap();
        // `a.txt` exists on the server: its conflict prompt holds the queue
        // so that `b.txt` stays queued.
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/a.txt", b"old", 0);
        let (tx, drained) = mpsc::channel();
        let observer = Arc::new(Recorder { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let (release, gate) = mpsc::channel();
        let resolver = Arc::new(GatedResolver { release: Mutex::new(gate), asked: Mutex::new(Vec::new()) });
        let queue = FfiTransferQueue::new(memory_connection(&server), observer.clone(), resolver.clone(), None);

        let ids = queue.enqueue(vec![upload(&local, "a.txt", b"hello"), upload(&local, "b.txt", b"world")]);
        let (a, b) = (ids[0], ids[1]);
        wait_for(|| !resolver.asked.lock().unwrap().is_empty());
        assert_eq!(*resolver.asked.lock().unwrap(), vec![("a.txt".to_string(), 5, Some(3))]);

        let has = |event: Event| observer.events.lock().unwrap().contains(&event);
        assert!(queue.pause(b));
        assert!(has(Event::Status(b, FfiStatus::Paused)));
        assert!(!queue.pause(9999));
        assert!(queue.resume(b));
        assert!(queue.cancel(b));
        assert!(has(Event::Status(b, FfiStatus::Cancelled)));
        assert!(queue.retry(b));
        assert!(queue.pause_all().contains(&b));
        assert!(queue.resume_all().contains(&b));
        assert!(queue.cancel(b));
        assert!(queue.remove(b));
        assert!(has(Event::Removed(b)));
        assert!(!queue.remove(b));

        release.send(FfiConflictAction::Skip).unwrap();
        drained.recv_timeout(Duration::from_secs(10)).expect("queue drained");
        assert_eq!(server.file("/srv/a.txt").as_deref(), Some(&b"old"[..]));
        assert_eq!(server.file("/srv/b.txt"), None);
        // `a` was skipped: it counts as succeeded, not as inactive.
        assert!(queue.discard_inactive().is_empty());
        assert_eq!(queue.clear_succeeded(), vec![a]);
        assert!(has(Event::Removed(a)));
        assert!(queue.clear_finished().is_empty());

        // A later round works as before.
        let c = queue.enqueue(vec![upload(&local, "c.txt", b"c")])[0];
        wait_for(|| !queue.is_running() || has(Event::Status(c, FfiStatus::Completed)));
        assert!(queue.clear_succeeded().contains(&c));
        let _ = std::fs::remove_dir_all(&local);
    }

    #[test]
    fn ffi_resume_conflict_action_roundtrip() {
        use cargo_core::transfer::{ConflictAction, ConflictResolution};
        assert_eq!(ConflictAction::from(FfiConflictAction::Resume), ConflictAction::Resume);
        let resolution = ConflictResolution::from(FfiConflictAnswer { action: FfiConflictAction::Resume, apply_to_queue: true });
        assert_eq!(resolution.action, ConflictAction::Resume);
        assert!(resolution.apply_to_queue);
    }

    struct FakeVerifier {
        calls: Mutex<Vec<(String, u16, String, String, bool)>>,
        answer: bool,
    }

    #[async_trait::async_trait]
    impl FfiHostKeyVerifier for FakeVerifier {
        async fn verify(&self, host: String, port: u16, key_type: String, fingerprint: String, changed: bool) -> bool {
            self.calls.lock().unwrap().push((host, port, key_type, fingerprint, changed));
            self.answer
        }
    }

    #[test]
    fn ffi_host_key_verifier_bridge() {
        use cargo_core::host_keys::{HostKey, HostKeyStatus, HostKeyVerifier};
        let fake = Arc::new(FakeVerifier { calls: Mutex::new(Vec::new()), answer: true });
        let bridge = connection::HostKeyBridge::new(fake.clone());
        let key = HostKey { key_type: "ssh-ed25519".into(), fingerprint: "SHA256:abc".into() };
        cargo_core::connection::runtime().block_on(async {
            assert!(bridge.verify("example.org", 22, &key, HostKeyStatus::Changed).await);
            assert!(bridge.verify("example.org", 2222, &key, HostKeyStatus::Unknown).await);
            // Never delegated: a stored key is trusted, a revoked one is not.
            assert!(bridge.verify("example.org", 22, &key, HostKeyStatus::Known).await);
            assert!(!bridge.verify("example.org", 22, &key, HostKeyStatus::Revoked).await);
        });
        let k = |port, changed| ("example.org".to_string(), port, "ssh-ed25519".to_string(), "SHA256:abc".to_string(), changed);
        assert_eq!(*fake.calls.lock().unwrap(), vec![k(22, true), k(2222, false)]);
    }

    struct StuckVerifier;

    #[async_trait::async_trait]
    impl FfiHostKeyVerifier for StuckVerifier {
        async fn verify(&self, _: String, _: u16, _: String, _: String, _: bool) -> bool {
            std::future::pending().await
        }
    }

    struct PanickingVerifier;

    #[async_trait::async_trait]
    impl FfiHostKeyVerifier for PanickingVerifier {
        async fn verify(&self, _: String, _: u16, _: String, _: String, _: bool) -> bool {
            panic!("foreign callback failed");
        }
    }

    fn ask(bridge: &connection::HostKeyBridge) -> bool {
        use cargo_core::host_keys::{HostKey, HostKeyStatus, HostKeyVerifier};
        let key = HostKey { key_type: "ssh-ed25519".into(), fingerprint: "SHA256:abc".into() };
        // The outer timeout only keeps a broken bridge from hanging the test run.
        cargo_core::connection::runtime().block_on(async {
            tokio::time::timeout(Duration::from_secs(5), bridge.verify("h", 22, &key, HostKeyStatus::Unknown))
                .await
                .expect("bridge must answer by itself")
        })
    }

    #[test]
    fn host_key_bridge_fails_closed_when_nobody_answers() {
        let bridge = connection::HostKeyBridge::with_timeout(Arc::new(StuckVerifier), Duration::from_millis(100));
        assert!(!ask(&bridge));
    }

    #[test]
    fn host_key_bridge_fails_closed_when_the_callback_panics() {
        let bridge = connection::HostKeyBridge::with_timeout(Arc::new(PanickingVerifier), Duration::from_secs(60));
        assert!(!ask(&bridge));
    }

    #[test]
    fn host_key_errors_map_to_distinct_variants() {
        use cargo_core::protocol::ProtocolError;
        assert!(matches!(FfiError::from(ProtocolError::HostKeyRejected), FfiError::HostKeyRejected(_)));
        assert!(matches!(FfiError::from(ProtocolError::HostKeyRevoked), FfiError::HostKeyRevoked(_)));
    }

    #[test]
    fn overwrite_passes_through_the_request_both_ways() {
        for overwrite in [None, Some(FfiOverwrite::Always), Some(FfiOverwrite::IfUnchanged { size: 7, modified: Some(9) })] {
            let request = FfiTransferRequest {
                filename: "a".into(),
                local_path: "/tmp/a".into(),
                remote_path: "/a".into(),
                direction: FfiDirection::Upload,
                overwrite,
            };
            let core = cargo_core::transfer::TransferRequest::from(request.clone());
            assert_eq!(core.overwrite.is_some(), overwrite.is_some());
            assert_eq!(FfiTransferRequest::from(core), request);
        }
    }

    #[test]
    fn remote_changed_note_is_the_core_token() {
        assert_eq!(remote_changed_note(), cargo_core::transfer::REMOTE_CHANGED);
    }

    struct EditRecorder {
        opened: Mutex<Vec<(u64, String)>>,
    }

    impl FfiEditObserver for EditRecorder {
        fn session_changed(&self, _info: FfiEditSessionInfo) {}
        fn session_removed(&self, _id: u64, _reason: Option<String>) {}
        fn open_file(&self, id: u64, local_path: String) {
            self.opened.lock().unwrap().push((id, local_path));
        }
    }

    struct Yes {
        asked: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl FfiEditPrompter for Yes {
        async fn ask_upload(&self, filename: String) -> FfiUploadAnswer {
            self.asked.lock().unwrap().push(filename);
            FfiUploadAnswer::Upload { dont_ask_again: false }
        }
        async fn ask_overwrite_changed(&self, _filename: String) -> bool {
            false
        }
    }

    #[test]
    fn ffi_edit_session_round_trip() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/index.php", b"<?php 1", 100);
        let cache = std::env::temp_dir().join(format!("cargo-ffi-edit-{}", uuid::Uuid::new_v4()));
        let editor = Arc::new(EditRecorder { opened: Mutex::new(Vec::new()) });
        let prompter = Arc::new(Yes { asked: Mutex::new(Vec::new()) });
        let edits = FfiEditSessions::new(cache.display().to_string(), editor.clone(), prompter.clone());
        let (tx, _drained) = mpsc::channel();
        let observer = Arc::new(Recorder { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let queue = FfiTransferQueue::new(memory_connection(&server), observer, Arc::new(NoConflicts), Some(edits.clone()));
        edits.attach(queue.clone(), "t@mem".into());

        let id = edits.open("/srv/index.php".into()).expect("attached");
        wait_for(|| edits.sessions().iter().any(|s| s.id == id && s.state == FfiEditState::Open));
        let local = edits.sessions()[0].local_path.clone();
        assert_eq!(std::fs::read(&local).unwrap(), b"<?php 1");
        assert_eq!(*editor.opened.lock().unwrap(), vec![(id, local.clone())]);
        assert!(edits.unsent().is_empty());
        assert!(!edits.holds_queue(queue.clone()), "an open session holds no queue");

        std::fs::write(&local, b"<?php 2").unwrap();
        edits.file_changed(id);
        wait_for(|| server.file("/srv/index.php").as_deref() == Some(&b"<?php 2"[..]));
        wait_for(|| edits.sessions().iter().any(|s| s.id == id && s.state == FfiEditState::Open));
        assert_eq!(*prompter.asked.lock().unwrap(), vec!["index.php".to_string()]);

        // Saved but not reported: unsent; "Close" with "Upload" sends it and
        // ends the session.
        std::fs::write(&local, b"<?php 3").unwrap();
        assert_eq!(edits.unsent().iter().map(|s| s.id).collect::<Vec<_>>(), vec![id]);
        edits.close_after_upload(id);
        wait_for(|| edits.sessions().is_empty());
        assert_eq!(server.file("/srv/index.php").unwrap(), b"<?php 3");

        let id = edits.open("/srv/index.php".into()).expect("attached");
        wait_for(|| edits.sessions().iter().any(|s| s.id == id && s.state == FfiEditState::Open));
        edits.close(id);
        assert!(edits.sessions().is_empty());
        edits.detach();
        edits.discard_all();
        assert!(!cache.exists());
    }

    /// Panics on the first question of each kind, then agrees.
    struct PanicOnce {
        asked: Mutex<u32>,
    }

    #[async_trait::async_trait]
    impl FfiEditPrompter for PanicOnce {
        async fn ask_upload(&self, _filename: String) -> FfiUploadAnswer {
            let mut asked = self.asked.lock().unwrap();
            *asked += 1;
            if *asked == 1 {
                drop(asked);
                panic!("foreign callback failed");
            }
            FfiUploadAnswer::Upload { dont_ask_again: false }
        }
        async fn ask_overwrite_changed(&self, _filename: String) -> bool {
            panic!("foreign callback failed");
        }
    }

    #[test]
    fn edit_prompter_bridge_fails_safe_when_the_callback_panics() {
        use cargo_core::edit::{EditPrompter, UploadAnswer};
        let bridge = edit::EditPrompterBridge(Arc::new(PanicOnce { asked: Mutex::new(5) }));
        cargo_core::connection::runtime().block_on(async {
            assert_eq!(bridge.ask_upload("a").await, UploadAnswer::Upload { dont_ask_again: false });
            assert!(!bridge.ask_overwrite_changed("a").await);
        });
        let bridge = edit::EditPrompterBridge(Arc::new(PanicOnce { asked: Mutex::new(0) }));
        cargo_core::connection::runtime().block_on(async {
            assert_eq!(bridge.ask_upload("a").await, UploadAnswer::Skip);
        });
    }

    #[test]
    fn panicking_prompter_leaves_the_session_dirty_and_asks_again() {
        let server = MemoryProtocol::new().with_dir("/srv").with_file("/srv/index.php", b"<?php 1", 100);
        let cache = std::env::temp_dir().join(format!("cargo-ffi-edit-{}", uuid::Uuid::new_v4()));
        let editor = Arc::new(EditRecorder { opened: Mutex::new(Vec::new()) });
        let prompter = Arc::new(PanicOnce { asked: Mutex::new(0) });
        let edits = FfiEditSessions::new(cache.display().to_string(), editor, prompter.clone());
        let (tx, _drained) = mpsc::channel();
        let observer = Arc::new(Recorder { events: Mutex::new(Vec::new()), drained: Mutex::new(tx) });
        let queue = FfiTransferQueue::new(memory_connection(&server), observer, Arc::new(NoConflicts), Some(edits.clone()));
        edits.attach(queue.clone(), "t@mem".into());

        let id = edits.open("/srv/index.php".into()).unwrap();
        wait_for(|| edits.sessions().iter().any(|s| s.id == id && s.state == FfiEditState::Open));
        let local = edits.sessions()[0].local_path.clone();

        std::fs::write(&local, b"<?php 2").unwrap();
        edits.file_changed(id);
        wait_for(|| edits.sessions().iter().any(|s| s.id == id && s.state == FfiEditState::Dirty));
        assert_eq!(server.file("/srv/index.php").as_deref(), Some(&b"<?php 1"[..]));

        // Not busy any more: the next save asks again and uploads.
        std::fs::write(&local, b"<?php 3").unwrap();
        edits.file_changed(id);
        wait_for(|| server.file("/srv/index.php").as_deref() == Some(&b"<?php 3"[..]));
        assert_eq!(*prompter.asked.lock().unwrap(), 2);
        edits.discard_all();
    }
}
