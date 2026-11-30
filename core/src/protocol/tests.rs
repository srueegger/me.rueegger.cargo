// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Integration tests against real servers.
//!
//! They are ignored by default. `scripts/vm-protocol-test.sh` sets up
//! vsftpd (FTP + FTPS) and OpenSSH in the Multipass VM and runs them with:
//!
//! ```text
//! CARGO_IT_HOST=127.0.0.1 CARGO_IT_USER=... CARGO_IT_PASS=... \
//!     cargo test -p cargo-core -- --ignored --test-threads=1
//! ```
//!
//! `CARGO_IT_KEY` (path to an unencrypted private key accepted by the user)
//! additionally enables the SFTP key-file test.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use super::sftp::SftpProtocol;
use super::{
    AuthMethod, ConnectionConfig, Interruption, ProgressSender, Protocol, ProtocolError, ProtocolType,
    TransferControl, TransferProgress, create_protocol,
};
use crate::host_keys::{AcceptAll, HostKey, HostKeyStatus, HostKeyVerifier, KnownHosts};

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for integration tests"))
}

fn config(protocol: ProtocolType, auth: AuthMethod) -> ConnectionConfig {
    ConnectionConfig {
        protocol,
        host: env("CARGO_IT_HOST"),
        port: ConnectionConfig::default_port(protocol),
        username: env("CARGO_IT_USER"),
        auth,
    }
}

fn password() -> AuthMethod {
    AuthMethod::Password(env("CARGO_IT_PASS"))
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cargo-it-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A protocol for the tests. SFTP keeps the server keys it learns in a
/// scratch `known_hosts`, never in the user's files.
fn new_protocol(protocol: ProtocolType) -> Box<dyn Protocol> {
    match protocol {
        ProtocolType::Sftp => Box::new(sftp_with(&scratch_dir("known-hosts").join("known_hosts"))),
        _ => create_protocol(protocol),
    }
}

fn sftp_with(known_hosts: &Path) -> SftpProtocol {
    SftpProtocol::with_known_hosts(KnownHosts::with_paths(known_hosts.to_path_buf(), vec![]))
}

fn accept_all() -> Arc<dyn HostKeyVerifier> {
    Arc::new(AcceptAll)
}

/// Runs the full file workflow the UI relies on: list, mkdir, upload with
/// progress, download, rename, chmod, delete.
fn roundtrip(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut proto = new_protocol(config.protocol);
        proto.connect(&config, accept_all()).await.expect("connect");

        let home = proto.get_current_dir().await.expect("pwd");
        let base = format!("{}/it-{tag}-{}", home.trim_end_matches('/'), uuid::Uuid::new_v4());
        proto.mkdir(&base).await.expect("mkdir");

        // 3 MiB of non-repeating data, larger than any single buffer
        let payload: Vec<u8> = (0..3 * 1024 * 1024u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let local = scratch_dir(tag);
        let src = local.join("upload.bin");
        std::fs::write(&src, &payload).unwrap();

        let remote = format!("{base}/data.bin");
        let (tx, rx) = async_channel::unbounded();
        proto.upload(&src, &remote, 0, Some(tx), &TransferControl::new()).await.expect("upload");
        let mut last = None;
        while let Ok(p) = rx.try_recv() {
            last = Some(p);
        }
        let last = last.expect("upload progress");
        assert_eq!(last.bytes_transferred, payload.len() as u64);

        let entries = proto.list_dir(&base).await.expect("list");
        let entry = entries.iter().find(|e| e.name == "data.bin").expect("entry listed");
        assert!(!entry.is_dir);
        assert_eq!(entry.size, payload.len() as u64);

        let dst = local.join("download.bin");
        proto.download(&remote, &dst, 0, None, &TransferControl::new()).await.expect("download");
        assert!(std::fs::read(&dst).unwrap() == payload, "downloaded data differs");

        let renamed = format!("{base}/renamed.bin");
        proto.rename(&remote, &renamed).await.expect("rename");
        proto.chmod(&renamed, 0o600).await.expect("chmod");
        let entries = proto.list_dir(&base).await.expect("list after rename");
        let entry = entries.iter().find(|e| e.name == "renamed.bin").expect("renamed listed");
        // SFTP reports octal ("600"), FTP the ls-style string ("-rw-------");
        // the chmod dialog understands both.
        let perms = entry.permissions.as_deref().unwrap_or("");
        assert!(perms == "600" || perms.ends_with("rw-------"), "unexpected permissions {perms}");

        proto.delete(&renamed).await.expect("delete");
        proto.delete_dir(&base).await.expect("rmdir");
        assert!(
            !proto
                .list_dir(&home)
                .await
                .expect("list home")
                .iter()
                .any(|e| base.ends_with(&e.name)),
            "test directory still present"
        );

        proto.disconnect().await.expect("disconnect");
        let _ = std::fs::remove_dir_all(&local);
    });
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn ftp_roundtrip() {
    roundtrip(config(ProtocolType::Ftp, password()), "ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn ftps_roundtrip() {
    roundtrip(config(ProtocolType::Ftps, password()), "ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_password_roundtrip() {
    roundtrip(config(ProtocolType::Sftp, password()), "sftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_keyfile_roundtrip() {
    let auth = AuthMethod::KeyFile {
        path: env("CARGO_IT_KEY"),
        passphrase: None,
    };
    roundtrip(config(ProtocolType::Sftp, auth), "sftp-key");
}

/// A failed download (local folder missing) must not leave the FTP control
/// connection out of step: the queue continues with the next transfer.
#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn ftp_connection_survives_failed_download() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let config = config(ProtocolType::Ftp, password());
        let mut proto = new_protocol(ProtocolType::Ftp);
        proto.connect(&config, accept_all()).await.expect("connect");
        let home = proto.get_current_dir().await.expect("pwd");
        let local = scratch_dir("ftp-fail");
        let src = local.join("x.bin");
        std::fs::write(&src, vec![7u8; 200_000]).unwrap();
        let remote = format!("{}/it-fail-{}.bin", home.trim_end_matches('/'), uuid::Uuid::new_v4());
        proto.upload(&src, &remote, 0, None, &TransferControl::new()).await.expect("upload");

        let missing = local.join("no-such-dir").join("x.bin");
        assert!(proto.download(&remote, &missing, 0, None, &TransferControl::new()).await.is_err());

        // The next commands must still work and see the right replies.
        let dst = local.join("again.bin");
        proto.download(&remote, &dst, 0, None, &TransferControl::new()).await.expect("download after failure");
        assert_eq!(std::fs::read(&dst).unwrap().len(), 200_000);
        assert!(proto.list_dir(&home).await.expect("list after failure").iter().any(|e| remote.ends_with(&e.name)));
        proto.delete(&remote).await.expect("delete");
        proto.disconnect().await.expect("disconnect");
        let _ = std::fs::remove_dir_all(&local);
    });
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn wrong_password_is_rejected() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    for protocol in [ProtocolType::Ftp, ProtocolType::Sftp] {
        let config = config(protocol, AuthMethod::Password("definitely-wrong".into()));
        let mut proto = new_protocol(protocol);
        let result = rt.block_on(proto.connect(&config, accept_all()));
        assert!(result.is_err(), "{protocol} accepted a wrong password");
    }
}

// Pause, cancel and resume. The transfers are large enough that a request on
// the first progress event always arrives while data is still flowing.

const LARGE: usize = 32 * 1024 * 1024;

fn large_payload() -> Vec<u8> {
    (0..LARGE as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8 ^ (i >> 13) as u8).collect()
}

/// A connected protocol with a fresh remote test directory and a local
/// scratch directory holding `LARGE` bytes in `source.bin`.
struct Fixture {
    proto: Box<dyn Protocol>,
    base: String,
    local: PathBuf,
    payload: Vec<u8>,
}

impl Fixture {
    async fn new(config: &ConnectionConfig, tag: &str) -> Self {
        let mut proto = new_protocol(config.protocol);
        proto.connect(config, accept_all()).await.expect("connect");
        let home = proto.get_current_dir().await.expect("pwd");
        let base = format!("{}/it-{tag}-{}", home.trim_end_matches('/'), uuid::Uuid::new_v4());
        proto.mkdir(&base).await.expect("mkdir");
        let local = scratch_dir(tag);
        let payload = large_payload();
        std::fs::write(local.join("source.bin"), &payload).unwrap();
        Self { proto, base, local, payload }
    }

    fn source(&self) -> PathBuf {
        self.local.join("source.bin")
    }

    fn remote(&self, name: &str) -> String {
        format!("{}/{name}", self.base)
    }

    /// Puts the payload on the server as `name`, without interruption.
    async fn put(&self, name: &str) -> String {
        let remote = self.remote(name);
        self.proto.upload(&self.source(), &remote, 0, None, &TransferControl::new()).await.expect("upload");
        remote
    }

    async fn remote_size(&self, name: &str) -> u64 {
        let entries = self.proto.list_dir(&self.base).await.expect("list");
        entries.iter().find(|e| e.name == name).expect("remote file listed").size
    }

    async fn cleanup(mut self) {
        for entry in self.proto.list_dir(&self.base).await.expect("list for cleanup") {
            self.proto.delete(&self.remote(&entry.name)).await.expect("delete");
        }
        self.proto.delete_dir(&self.base).await.expect("rmdir");
        self.proto.disconnect().await.expect("disconnect");
        let _ = std::fs::remove_dir_all(&self.local);
    }
}

/// A progress channel that applies `request` to `control` on the first event
/// with transferred bytes. The task yields the moment of the request.
fn interrupt_on_first_progress(
    control: &TransferControl,
    request: fn(&TransferControl),
) -> (ProgressSender, tokio::task::JoinHandle<Option<Instant>>) {
    let (tx, rx) = async_channel::unbounded::<TransferProgress>();
    let control = control.clone();
    let task = tokio::spawn(async move {
        while let Ok(progress) = rx.recv().await {
            if progress.bytes_transferred > 0 {
                let at = Instant::now();
                request(&control);
                return Some(at);
            }
        }
        None
    });
    (tx, task)
}

fn assert_interrupted(result: super::Result<()>, expected: Interruption) {
    match result {
        Err(ProtocolError::Interrupted(got)) => assert_eq!(got, expected),
        other => panic!("expected Interrupted({expected:?}), got {other:?}"),
    }
}

/// Collects the progress events of a finished transfer.
fn drain(rx: &async_channel::Receiver<TransferProgress>) -> Vec<u64> {
    std::iter::from_fn(|| rx.try_recv().ok()).map(|p| p.bytes_transferred).collect()
}

fn resume_download(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fx = Fixture::new(&config, tag).await;
        let remote = fx.put("data.bin").await;
        let dst = fx.local.join("download.bin");

        let control = TransferControl::new();
        let (tx, watcher) = interrupt_on_first_progress(&control, TransferControl::pause);
        assert_interrupted(fx.proto.download(&remote, &dst, 0, Some(tx), &control).await, Interruption::Pause);
        assert!(watcher.await.unwrap().is_some(), "no progress before the pause");

        let partial = std::fs::metadata(&dst).unwrap().len();
        assert!(partial > 0 && partial < LARGE as u64, "partial size {partial}");

        let (tx, rx) = async_channel::unbounded();
        fx.proto.download(&remote, &dst, partial, Some(tx), &TransferControl::new()).await.expect("resumed download");
        let events = drain(&rx);
        assert!(events.iter().all(|&b| b >= partial), "progress below the offset: {events:?}");
        assert_eq!(events.last().copied(), Some(LARGE as u64));
        assert!(std::fs::read(&dst).unwrap() == fx.payload, "resumed download differs");
        fx.cleanup().await;
    });
}

fn resume_upload(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fx = Fixture::new(&config, tag).await;
        let remote = fx.remote("data.bin");

        let control = TransferControl::new();
        let (tx, watcher) = interrupt_on_first_progress(&control, TransferControl::pause);
        assert_interrupted(fx.proto.upload(&fx.source(), &remote, 0, Some(tx), &control).await, Interruption::Pause);
        assert!(watcher.await.unwrap().is_some(), "no progress before the pause");

        let partial = fx.remote_size("data.bin").await;
        assert!(partial > 0 && partial < LARGE as u64, "partial size {partial}");

        let (tx, rx) = async_channel::unbounded();
        fx.proto.upload(&fx.source(), &remote, partial, Some(tx), &TransferControl::new()).await.expect("resumed upload");
        let events = drain(&rx);
        assert!(events.iter().all(|&b| b >= partial), "progress below the offset: {events:?}");
        assert_eq!(events.last().copied(), Some(LARGE as u64));

        let dst = fx.local.join("check.bin");
        fx.proto.download(&remote, &dst, 0, None, &TransferControl::new()).await.expect("download");
        assert!(std::fs::read(&dst).unwrap() == fx.payload, "resumed upload differs");
        fx.cleanup().await;
    });
}

/// After an interrupted download the FTP control connection is in step again.
fn abort_keeps_control_connection(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fx = Fixture::new(&config, tag).await;
        let remote = fx.put("data.bin").await;

        let control = TransferControl::new();
        let (tx, _watcher) = interrupt_on_first_progress(&control, TransferControl::pause);
        let dst = fx.local.join("download.bin");
        assert_interrupted(fx.proto.download(&remote, &dst, 0, Some(tx), &control).await, Interruption::Pause);

        assert!(fx.proto.is_connected(), "abort dropped the connection");
        fx.proto.list_dir("/").await.expect("list after abort");
        fx.cleanup().await;
    });
}

/// A cancel stops a download and an upload within one second.
fn cancel_returns_interrupted(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fx = Fixture::new(&config, tag).await;
        let remote = fx.put("data.bin").await;

        let control = TransferControl::new();
        let (tx, watcher) = interrupt_on_first_progress(&control, TransferControl::cancel);
        let result = fx.proto.download(&remote, &fx.local.join("download.bin"), 0, Some(tx), &control).await;
        let requested = watcher.await.unwrap();
        let elapsed = requested.unwrap_or_else(|| panic!("no progress before the cancel: {result:?}")).elapsed();
        assert_interrupted(result, Interruption::Cancel);
        assert!(elapsed < Duration::from_secs(1), "download cancel took {elapsed:?}");

        let control = TransferControl::new();
        let (tx, watcher) = interrupt_on_first_progress(&control, TransferControl::cancel);
        let result = fx.proto.upload(&fx.source(), &fx.remote("up.bin"), 0, Some(tx), &control).await;
        let requested = watcher.await.unwrap();
        let elapsed = requested.unwrap_or_else(|| panic!("no progress before the cancel: {result:?}")).elapsed();
        assert_interrupted(result, Interruption::Cancel);
        assert!(elapsed < Duration::from_secs(1), "upload cancel took {elapsed:?}");
        fx.cleanup().await;
    });
}

/// Continuing a download past the end of the remote file (it shrank since
/// the partial file was written) must fail and leave the local file alone.
fn resume_download_beyond_remote_size_fails(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let fx = Fixture::new(&config, tag).await;
        let remote = fx.put("data.bin").await;
        let dst = fx.local.join("download.bin");
        let offset = LARGE as u64 + 4096;
        std::fs::write(&dst, vec![1u8; offset as usize]).unwrap();

        let result = fx.proto.download(&remote, &dst, offset, None, &TransferControl::new()).await;
        assert!(matches!(result, Err(ProtocolError::TransferFailed(_))), "expected TransferFailed, got {result:?}");
        assert_eq!(std::fs::metadata(&dst).unwrap().len(), offset, "local file changed");
        fx.proto.list_dir(&fx.base).await.expect("list after refused resume");
        fx.cleanup().await;
    });
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_download_beyond_remote_size_fails_ftp() {
    resume_download_beyond_remote_size_fails(config(ProtocolType::Ftp, password()), "beyond-ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_download_beyond_remote_size_fails_ftps() {
    resume_download_beyond_remote_size_fails(config(ProtocolType::Ftps, password()), "beyond-ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_download_ftp() {
    resume_download(config(ProtocolType::Ftp, password()), "resume-down-ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_download_ftps() {
    resume_download(config(ProtocolType::Ftps, password()), "resume-down-ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_download_sftp() {
    resume_download(config(ProtocolType::Sftp, password()), "resume-down-sftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_upload_ftp() {
    resume_upload(config(ProtocolType::Ftp, password()), "resume-up-ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_upload_ftps() {
    resume_upload(config(ProtocolType::Ftps, password()), "resume-up-ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn resume_upload_sftp() {
    resume_upload(config(ProtocolType::Sftp, password()), "resume-up-sftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn abort_keeps_control_connection_ftp() {
    abort_keeps_control_connection(config(ProtocolType::Ftp, password()), "abort-ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn abort_keeps_control_connection_ftps() {
    abort_keeps_control_connection(config(ProtocolType::Ftps, password()), "abort-ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn cancel_returns_interrupted_ftp() {
    cancel_returns_interrupted(config(ProtocolType::Ftp, password()), "cancel-ftp");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn cancel_returns_interrupted_ftps() {
    cancel_returns_interrupted(config(ProtocolType::Ftps, password()), "cancel-ftps");
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn cancel_returns_interrupted_sftp() {
    cancel_returns_interrupted(config(ProtocolType::Sftp, password()), "cancel-sftp");
}

// SFTP server keys. Each test starts with its own empty `known_hosts`.

/// Answers every question with `answer` and records it.
struct CountingVerifier {
    answer: bool,
    asked: Mutex<Vec<(String, u16, HostKey, HostKeyStatus)>>,
}

impl CountingVerifier {
    fn new(answer: bool) -> Arc<Self> {
        Arc::new(Self { answer, asked: Mutex::new(Vec::new()) })
    }

    fn asked(&self) -> Vec<(String, u16, HostKey, HostKeyStatus)> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl HostKeyVerifier for CountingVerifier {
    async fn verify(&self, host: &str, port: u16, key: &HostKey, status: HostKeyStatus) -> bool {
        self.asked.lock().unwrap().push((host.to_string(), port, key.clone(), status));
        self.answer
    }
}

fn sftp_config() -> ConnectionConfig {
    config(ProtocolType::Sftp, password())
}

/// Connects with a fresh protocol on `known_hosts` and disconnects again.
async fn sftp_connect(known_hosts: &Path, verifier: Arc<CountingVerifier>) -> super::Result<()> {
    let mut proto = sftp_with(known_hosts);
    proto.connect(&sftp_config(), verifier).await?;
    proto.list_dir(&proto.get_current_dir().await.expect("pwd")).await.expect("list");
    proto.disconnect().await.expect("disconnect");
    Ok(())
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_first_connect_asks_unknown() {
    let dir = scratch_dir("hostkey-first");
    let known_hosts = dir.join("cargo").join("known_hosts");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let verifier = CountingVerifier::new(true);
    rt.block_on(sftp_connect(&known_hosts, verifier.clone())).expect("connect");

    let asked = verifier.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let (host, port, key, status) = &asked[0];
    let config = sftp_config();
    assert_eq!((host.as_str(), *port), (config.host.as_str(), config.port));
    assert_eq!(*status, HostKeyStatus::Unknown);
    assert!(key.fingerprint.starts_with("SHA256:"), "{key:?}");
    assert!(!key.key_type.is_empty());
    let stored = std::fs::read_to_string(&known_hosts).expect("key learned");
    assert!(stored.starts_with(&format!("{} {} ", config.host, key.key_type)), "{stored}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_second_connect_does_not_ask() {
    let dir = scratch_dir("hostkey-second");
    let known_hosts = dir.join("known_hosts");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(sftp_connect(&known_hosts, CountingVerifier::new(true))).expect("first connect");

    let verifier = CountingVerifier::new(false);
    rt.block_on(sftp_connect(&known_hosts, verifier.clone())).expect("second connect");
    assert!(verifier.asked().is_empty(), "{:?}", verifier.asked());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_changed_key_asks_changed() {
    let dir = scratch_dir("hostkey-changed");
    let known_hosts = dir.join("known_hosts");
    // A key the server certainly does not have.
    let other_key = include_str!("../../testdata/host_keys/ed25519_a.pub").trim();
    let config = sftp_config();
    assert_eq!(config.port, 22);
    std::fs::write(&known_hosts, format!("{} {other_key}\n", config.host)).unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let verifier = CountingVerifier::new(true);
    rt.block_on(sftp_connect(&known_hosts, verifier.clone())).expect("connect");
    let asked = verifier.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].3, HostKeyStatus::Changed);

    // Trusting the new key replaced the old entry.
    let stored = std::fs::read_to_string(&known_hosts).unwrap();
    assert!(!stored.contains(other_key), "{stored}");
    assert_eq!(stored.lines().count(), 1, "{stored}");
    let verifier = CountingVerifier::new(false);
    rt.block_on(sftp_connect(&known_hosts, verifier.clone())).expect("connect after replace");
    assert!(verifier.asked().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_rejected_key_fails() {
    let dir = scratch_dir("hostkey-rejected");
    let known_hosts = dir.join("known_hosts");
    let rt = tokio::runtime::Runtime::new().unwrap();
    let verifier = CountingVerifier::new(false);
    let result = rt.block_on(sftp_connect(&known_hosts, verifier.clone()));
    assert!(matches!(result, Err(ProtocolError::HostKeyRejected)), "{result:?}");
    assert_eq!(result.unwrap_err().to_string(), "Server key not confirmed");
    assert_eq!(verifier.asked().len(), 1);
    assert!(!known_hosts.exists(), "a rejected key must not be stored");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs a server, see scripts/vm-protocol-test.sh"]
fn sftp_revoked_key_fails_without_asking() {
    let dir = scratch_dir("hostkey-revoked");
    let learned = dir.join("learned");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(sftp_connect(&learned, CountingVerifier::new(true))).expect("learn the server key");
    let stored = std::fs::read_to_string(&learned).unwrap();
    let (_, server_key) = stored.trim().split_once(' ').expect("host and key");

    // Revoked for every host, even though a plain entry trusts it as well.
    let known_hosts = dir.join("known_hosts");
    let text = format!("@revoked * {server_key}\n{}\n", stored.trim());
    std::fs::write(&known_hosts, &text).unwrap();

    let verifier = CountingVerifier::new(true);
    let result = rt.block_on(sftp_connect(&known_hosts, verifier.clone()));
    assert!(matches!(result, Err(ProtocolError::HostKeyRevoked)), "{result:?}");
    assert!(verifier.asked().is_empty(), "{:?}", verifier.asked());
    assert_eq!(std::fs::read_to_string(&known_hosts).unwrap(), text);
    let _ = std::fs::remove_dir_all(&dir);
}
