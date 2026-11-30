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

use std::path::PathBuf;

use super::{AuthMethod, ConnectionConfig, ProtocolType, TransferControl, create_protocol};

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

/// Runs the full file workflow the UI relies on: list, mkdir, upload with
/// progress, download, rename, chmod, delete.
fn roundtrip(config: ConnectionConfig, tag: &str) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut proto = create_protocol(config.protocol);
        proto.connect(&config).await.expect("connect");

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
        let mut proto = create_protocol(ProtocolType::Ftp);
        proto.connect(&config).await.expect("connect");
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
        let mut proto = create_protocol(protocol);
        let result = rt.block_on(proto.connect(&config));
        assert!(result.is_err(), "{protocol} accepted a wrong password");
    }
}
