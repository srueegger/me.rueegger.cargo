// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! SFTP server keys: `known_hosts` files and the question to the user.
//!
//! Cargo keeps its own `known_hosts` (OpenSSH format) and additionally reads
//! `~/.ssh/known_hosts`, which it never writes. The reader is lenient: a line
//! that cannot be parsed is logged and skipped instead of failing the whole
//! check. Hashed entries (`|1|salt|hash`) are matched like OpenSSH does;
//! Cargo itself writes plain entries. A key in an `@revoked` line is refused
//! for the hosts it names, like OpenSSH does; `@cert-authority` lines are not
//! evaluated.

use std::io::Write;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use data_encoding::BASE64;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::ssh_key::public::KeyData;
use russh::keys::ssh_key::{self, HashAlg};
use sha1::Sha1;

/// How a server key relates to the known keys of its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    /// The key is stored for this host.
    Known,
    /// No key is stored for this host.
    Unknown,
    /// Keys are stored for this host, but none of them is this key, whatever
    /// its type.
    Changed,
    /// An `@revoked` line matches this host and key. The key is refused
    /// without asking and never stored.
    Revoked,
}

/// A server key as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    /// OpenSSH algorithm name, e.g. `ssh-ed25519`.
    pub key_type: String,
    /// OpenSSH-style SHA-256 fingerprint, `SHA256:` plus unpadded Base64.
    pub fingerprint: String,
}

/// The `known_hosts` files Cargo consults.
///
/// `own` is Cargo's file: it is read first, and an entry there for a host
/// takes precedence over the `extra` files, which are only read.
#[derive(Debug, Clone)]
pub struct KnownHosts {
    own: PathBuf,
    extra: Vec<PathBuf>,
}

impl KnownHosts {
    /// `cargo/known_hosts` in the user data directory (next to `sites.json`)
    /// plus `~/.ssh/known_hosts`, read-only.
    pub fn default_paths() -> Self {
        let mut own = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        own.push("cargo");
        own.push("known_hosts");
        let extra = dirs::home_dir()
            .map(|home| home.join(".ssh").join("known_hosts"))
            .into_iter()
            .collect();
        Self { own, extra }
    }

    pub fn with_paths(own: PathBuf, extra: Vec<PathBuf>) -> Self {
        Self { own, extra }
    }

    /// Compares `key` with the stored keys of `host` on `port`.
    pub fn check(&self, host: &str, port: u16, key: &ssh_key::PublicKey) -> HostKeyStatus {
        let name = host_name(host, port);
        let own = read_entries(&self.own);
        let extra: Vec<Vec<Entry>> = self.extra.iter().map(|path| read_entries(path)).collect();

        // A revocation in any file wins over every plain entry.
        let revoked = std::iter::once(&own)
            .chain(&extra)
            .flatten()
            .any(|e| e.revoked && &e.key == key.key_data() && e.hosts.matches(&name));
        if revoked {
            return HostKeyStatus::Revoked;
        }

        match status_in(&own, &name, key.key_data()) {
            Some(true) => return HostKeyStatus::Known,
            Some(false) => return HostKeyStatus::Changed,
            None => {}
        }
        let mut host_seen = false;
        for entries in &extra {
            match status_in(entries, &name, key.key_data()) {
                Some(true) => return HostKeyStatus::Known,
                Some(false) => host_seen = true,
                None => {}
            }
        }
        if host_seen {
            HostKeyStatus::Changed
        } else {
            HostKeyStatus::Unknown
        }
    }

    /// Appends `key` for `host` on `port` to Cargo's file. A revoked key is
    /// refused.
    pub fn learn(&self, host: &str, port: u16, key: &ssh_key::PublicKey) -> std::io::Result<()> {
        self.refuse_revoked(host, port, key)?;
        let line = entry_line(host, port, key)?;
        if let Some(parent) = self.own.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing = read_bytes(&self.own)?;
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.own)?;
        if existing.last().is_some_and(|&b| b != b'\n') {
            file.write_all(b"\n")?;
        }
        file.write_all(line.as_bytes())
    }

    /// Makes `key` the only key of `host` on `port` in Cargo's file: every
    /// entry there that matches the host is dropped, all other lines stay as
    /// they are. The extra files are not touched; Cargo's entry wins over
    /// theirs.
    pub fn replace(&self, host: &str, port: u16, key: &ssh_key::PublicKey) -> std::io::Result<()> {
        self.refuse_revoked(host, port, key)?;
        let line = entry_line(host, port, key)?;
        let name = host_name(host, port);
        if let Some(parent) = self.own.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let existing = read_bytes(&self.own)?;
        let mut out = Vec::with_capacity(existing.len() + line.len());
        for raw in existing.split(|&b| b == b'\n') {
            if raw.is_empty() {
                continue;
            }
            // Revocations stay, whatever host they name.
            let matches = matches!(
                parse_line(&String::from_utf8_lossy(raw)),
                Ok(Some(entry)) if !entry.revoked && entry.hosts.matches(&name)
            );
            if !matches {
                out.extend_from_slice(raw);
                out.push(b'\n');
            }
        }
        out.extend_from_slice(line.as_bytes());

        // Write next to the file and rename, so a crash never leaves it half
        // written.
        let mut tmp = self.own.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, &out)?;
        std::fs::rename(&tmp, &self.own)
    }

    fn refuse_revoked(&self, host: &str, port: u16, key: &ssh_key::PublicKey) -> std::io::Result<()> {
        if self.check(host, port, key) == HostKeyStatus::Revoked {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the server key is revoked",
            ));
        }
        Ok(())
    }
}

/// Type and SHA-256 fingerprint of `key`, as `ssh-keygen -l` shows them.
pub fn fingerprint(key: &ssh_key::PublicKey) -> HostKey {
    HostKey {
        key_type: key.algorithm().as_str().to_string(),
        fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
    }
}

/// The host as OpenSSH writes it: `host` on port 22, `[host]:port` otherwise.
fn host_name(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 {
        host
    } else {
        format!("[{host}]:{port}")
    }
}

/// A plain `known_hosts` line for `key`, without comment.
fn entry_line(host: &str, port: u16, key: &ssh_key::PublicKey) -> std::io::Result<String> {
    let key = ssh_key::PublicKey::new(key.key_data().clone(), "")
        .to_openssh()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(format!("{} {}\n", host_name(host, port), key.trim_end()))
}

/// The file's bytes; a missing file is empty.
fn read_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// `Some(true)` if `entries` store `key` for `name`, `Some(false)` if they
/// store only other keys for it, `None` if they do not know the host.
/// Revocations do not count as stored keys.
fn status_in(entries: &[Entry], name: &str, key: &KeyData) -> Option<bool> {
    let mut host_seen = false;
    for entry in entries.iter().filter(|e| !e.revoked) {
        if entry.hosts.matches(name) {
            if &entry.key == key {
                return Some(true);
            }
            host_seen = true;
        }
    }
    host_seen.then_some(false)
}

fn read_entries(path: &Path) -> Vec<Entry> {
    let bytes = match read_bytes(path) {
        Ok(bytes) => bytes,
        Err(e) => {
            log::warn!("Cannot read {}: {e}", path.display());
            return Vec::new();
        }
    };
    let mut entries = Vec::new();
    for (index, raw) in bytes.split(|&b| b == b'\n').enumerate() {
        match parse_line(&String::from_utf8_lossy(raw)) {
            Ok(Some(entry)) => entries.push(entry),
            Ok(None) => {}
            Err(e) => log::warn!("Skipping line {} of {}: {e}", index + 1, path.display()),
        }
    }
    entries
}

struct Entry {
    hosts: Hosts,
    key: KeyData,
    /// From an `@revoked` line: this key must be refused for these hosts.
    revoked: bool,
}

enum Hosts {
    /// Comma-separated patterns, lowercased; `*` and `?` as wildcards, a
    /// leading `!` negates.
    Patterns(Vec<String>),
    /// `|1|salt|hash`: HMAC-SHA1 of the host name, keyed with the salt.
    Hashed { salt: Vec<u8>, hash: Vec<u8> },
}

impl Hosts {
    fn matches(&self, name: &str) -> bool {
        match self {
            Hosts::Hashed { salt, hash } => Hmac::<Sha1>::new_from_slice(salt)
                .map(|mac| mac.chain_update(name.as_bytes()).verify_slice(hash).is_ok())
                .unwrap_or(false),
            Hosts::Patterns(patterns) => {
                let mut matched = false;
                for pattern in patterns {
                    if let Some(negated) = pattern.strip_prefix('!') {
                        if wildcard_match(negated, name) {
                            return false;
                        }
                    } else if wildcard_match(pattern, name) {
                        matched = true;
                    }
                }
                matched
            }
        }
    }
}

/// Parses one line. `Ok(None)` for blank lines, comments and
/// `@cert-authority` lines.
fn parse_line(line: &str) -> Result<Option<Entry>, String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return Ok(None);
    }
    let mut fields = line.split_whitespace();
    let mut hosts = fields.next().unwrap_or_default();
    let mut revoked = false;
    if hosts.starts_with('@') {
        match hosts {
            "@revoked" => revoked = true,
            "@cert-authority" => {
                log::debug!("Ignoring known_hosts @cert-authority line");
                return Ok(None);
            }
            other => return Err(format!("unknown marker {other}")),
        }
        hosts = fields.next().ok_or("missing hosts")?;
    }
    let (Some(key_type), Some(key_base64)) = (fields.next(), fields.next()) else {
        return Err("missing key".into());
    };
    let key = ssh_key::PublicKey::from_openssh(&format!("{key_type} {key_base64}"))
        .map_err(|e| format!("invalid key: {e}"))?;
    let hosts = if let Some(hashed) = hosts.strip_prefix("|1|") {
        let (salt, hash) = hashed.split_once('|').ok_or("invalid hashed host")?;
        let decode = |s: &str| BASE64.decode(s.as_bytes()).map_err(|e| format!("invalid hashed host: {e}"));
        Hosts::Hashed { salt: decode(salt)?, hash: decode(hash)? }
    } else {
        Hosts::Patterns(hosts.split(',').map(str::to_ascii_lowercase).collect())
    };
    Ok(Some(Entry { hosts, key: key.key_data().clone(), revoked }))
}

/// Glob match with `*` (any run) and `?` (one character), as in OpenSSH host
/// patterns.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Asks whether to trust a server key that is not known
/// ([`HostKeyStatus::Unknown`]) or differs from the stored one
/// ([`HostKeyStatus::Changed`]). `true` trusts the key: it is then stored in
/// Cargo's `known_hosts`.
#[async_trait]
pub trait HostKeyVerifier: Send + Sync {
    async fn verify(&self, host: &str, port: u16, key: &HostKey, status: HostKeyStatus) -> bool;
}

/// Accepts every key, unknown or changed, without asking. Only for tests
/// and test connections (`test-support`); the frontends always ask the
/// user.
#[cfg(any(test, feature = "test-support"))]
pub struct AcceptAll;

#[cfg(any(test, feature = "test-support"))]
#[async_trait]
impl HostKeyVerifier for AcceptAll {
    async fn verify(&self, _host: &str, _port: u16, _key: &HostKey, _status: HostKeyStatus) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::PublicKey;

    const KEY_A: &str = include_str!("../testdata/host_keys/ed25519_a.pub");
    const KEY_B: &str = include_str!("../testdata/host_keys/ed25519_b.pub");
    const KEY_C: &str = include_str!("../testdata/host_keys/ecdsa_c.pub");
    /// `hashed.example.com` with key A, hashed by `ssh-keygen -H`.
    const HASHED_A: &str = "|1|J4L+7+BH1QeD0OCU4ZKzpvs61wQ=|kz6/jDIparyiN1MH7wx2SKp6ElM= \
        ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGNVjWcsLMw3Nmdyxj077oVKSNxGVbw8iRLeYX48HqnQ";

    fn key(text: &str) -> PublicKey {
        PublicKey::from_openssh(text.trim()).unwrap()
    }

    /// `key_type base64` of a test key, as it appears in a known_hosts line.
    fn entry(text: &str) -> String {
        text.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
    }

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("cargo-hostkeys-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn own(&self) -> PathBuf {
            self.0.join("cargo").join("known_hosts")
        }

        fn hosts(&self) -> KnownHosts {
            KnownHosts::with_paths(self.own(), vec![])
        }

        fn write_own(&self, text: &str) {
            std::fs::create_dir_all(self.own().parent().unwrap()).unwrap();
            std::fs::write(self.own(), text).unwrap();
        }

        fn read_own(&self) -> String {
            std::fs::read_to_string(self.own()).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn unknown_host_is_unknown() {
        let s = Scratch::new();
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_A)), HostKeyStatus::Unknown);
        s.write_own(&format!("other.org {}\n", entry(KEY_A)));
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_A)), HostKeyStatus::Unknown);
    }

    #[test]
    fn learned_key_is_known() {
        let s = Scratch::new();
        s.hosts().learn("example.com", 22, &key(KEY_A)).unwrap();
        assert_eq!(s.read_own(), format!("example.com {}\n", entry(KEY_A)));
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_A)), HostKeyStatus::Known);
        // Host names compare like OpenSSH: case does not matter.
        assert_eq!(s.hosts().check("Example.COM", 22, &key(KEY_A)), HostKeyStatus::Known);
    }

    #[test]
    fn other_key_same_type_is_changed() {
        let s = Scratch::new();
        s.hosts().learn("example.com", 22, &key(KEY_A)).unwrap();
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_B)), HostKeyStatus::Changed);
    }

    #[test]
    fn other_key_type_is_changed() {
        let s = Scratch::new();
        s.hosts().learn("example.com", 22, &key(KEY_A)).unwrap();
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_C)), HostKeyStatus::Changed);
    }

    #[test]
    fn hashed_entry_matches() {
        let s = Scratch::new();
        s.write_own(&format!("{HASHED_A}\n"));
        let hosts = s.hosts();
        assert_eq!(hosts.check("hashed.example.com", 22, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(hosts.check("hashed.example.com", 22, &key(KEY_B)), HostKeyStatus::Changed);
        assert_eq!(hosts.check("other.example.com", 22, &key(KEY_A)), HostKeyStatus::Unknown);
        assert_eq!(hosts.check("hashed.example.com", 2222, &key(KEY_A)), HostKeyStatus::Unknown);
    }

    #[test]
    fn unreadable_line_is_skipped() {
        let s = Scratch::new();
        s.write_own(&format!(
            "garbage\n\
             example.com ssh-ed25519 !!not-base64!!\n\
             |1|broken|hash ssh-ed25519 AAAA\n\
             # comment\n\
             \n\
             example.com {}\n",
            entry(KEY_A)
        ));
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_A)), HostKeyStatus::Known);
    }

    #[test]
    fn nonstandard_port_uses_brackets() {
        let s = Scratch::new();
        s.hosts().learn("example.com", 2222, &key(KEY_A)).unwrap();
        assert_eq!(s.read_own(), format!("[example.com]:2222 {}\n", entry(KEY_A)));
        assert_eq!(s.hosts().check("example.com", 2222, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(s.hosts().check("example.com", 22, &key(KEY_A)), HostKeyStatus::Unknown);
        assert_eq!(s.hosts().check("example.com", 2200, &key(KEY_A)), HostKeyStatus::Unknown);
    }

    #[test]
    fn replace_drops_all_old_entries_for_host() {
        let s = Scratch::new();
        s.write_own(&format!(
            "example.com {a}\nother.org {a}\n[example.com]:2222 {a}\nexample.com {c}\n",
            a = entry(KEY_A),
            c = entry(KEY_C)
        ));
        s.hosts().replace("example.com", 22, &key(KEY_B)).unwrap();
        assert_eq!(
            s.read_own(),
            format!(
                "other.org {a}\n[example.com]:2222 {a}\nexample.com {b}\n",
                a = entry(KEY_A),
                b = entry(KEY_B)
            )
        );
        let hosts = s.hosts();
        assert_eq!(hosts.check("example.com", 22, &key(KEY_B)), HostKeyStatus::Known);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Changed);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_C)), HostKeyStatus::Changed);
        assert_eq!(hosts.check("other.org", 22, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(hosts.check("example.com", 2222, &key(KEY_A)), HostKeyStatus::Known);
    }

    #[test]
    fn own_file_overrides_extra() {
        let s = Scratch::new();
        let extra = s.0.join("ssh_known_hosts");
        let extra_text = format!("example.com {}\nssh-only.org {}\n", entry(KEY_A), entry(KEY_A));
        std::fs::write(&extra, &extra_text).unwrap();
        let hosts = KnownHosts::with_paths(s.own(), vec![extra.clone()]);

        // Without an own entry, the extra file decides.
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_B)), HostKeyStatus::Changed);

        // Trusting a new key writes only the own file, which then wins.
        hosts.replace("example.com", 22, &key(KEY_B)).unwrap();
        assert_eq!(std::fs::read_to_string(&extra).unwrap(), extra_text);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_B)), HostKeyStatus::Known);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Changed);
        assert_eq!(hosts.check("ssh-only.org", 22, &key(KEY_A)), HostKeyStatus::Known);
    }

    #[test]
    fn revoked_key_is_revoked() {
        let s = Scratch::new();
        let extra = s.0.join("ssh_known_hosts");
        std::fs::write(&extra, format!("@revoked example.com {}\n", entry(KEY_A))).unwrap();
        s.write_own(&format!("example.com {}\n", entry(KEY_A)));
        let hosts = KnownHosts::with_paths(s.own(), vec![extra]);
        // A revocation anywhere wins over a plain entry for the same key.
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Revoked);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_B)), HostKeyStatus::Changed);
        assert_eq!(hosts.check("other.org", 22, &key(KEY_A)), HostKeyStatus::Unknown);

        // A revocation alone does not make the host known.
        s.write_own(&format!("@revoked example.com {}\n", entry(KEY_A)));
        let hosts = s.hosts();
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Revoked);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_B)), HostKeyStatus::Unknown);
    }

    #[test]
    fn revoked_key_via_wildcard_pattern() {
        let s = Scratch::new();
        s.write_own(&format!("@revoked * {}\n", entry(KEY_A)));
        let hosts = s.hosts();
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Revoked);
        assert_eq!(hosts.check("10.0.0.1", 2222, &key(KEY_A)), HostKeyStatus::Revoked);
        assert_eq!(hosts.check("example.com", 22, &key(KEY_C)), HostKeyStatus::Unknown);
    }

    #[test]
    fn revoked_key_is_never_learned() {
        let s = Scratch::new();
        let revoked = format!("@revoked * {}\nexample.com {}\n", entry(KEY_A), entry(KEY_C));
        s.write_own(&revoked);
        let hosts = s.hosts();
        assert!(hosts.learn("example.com", 22, &key(KEY_A)).is_err());
        assert!(hosts.replace("example.com", 22, &key(KEY_A)).is_err());
        assert_eq!(s.read_own(), revoked);

        // Trusting another key keeps the revocation.
        hosts.replace("example.com", 22, &key(KEY_B)).unwrap();
        assert_eq!(
            s.read_own(),
            format!("@revoked * {}\nexample.com {}\n", entry(KEY_A), entry(KEY_B))
        );
        assert_eq!(hosts.check("example.com", 22, &key(KEY_A)), HostKeyStatus::Revoked);
    }

    #[test]
    fn patterns_with_wildcards_and_negation() {
        let s = Scratch::new();
        s.write_own(&format!("*.example.com,!bad.example.com,host?.org {}\n", entry(KEY_A)));
        let hosts = s.hosts();
        assert_eq!(hosts.check("www.example.com", 22, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(hosts.check("host1.org", 22, &key(KEY_A)), HostKeyStatus::Known);
        assert_eq!(hosts.check("bad.example.com", 22, &key(KEY_A)), HostKeyStatus::Unknown);
        assert_eq!(hosts.check("host12.org", 22, &key(KEY_A)), HostKeyStatus::Unknown);
    }

    #[test]
    fn fingerprint_matches_openssh() {
        // `ssh-keygen -lf core/testdata/host_keys/ed25519_a.pub`
        assert_eq!(
            fingerprint(&key(KEY_A)),
            HostKey {
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:9/+Aoo2U18LKlICLhDgYj4Ekfi1uOoEhPg3IQd/zTz8".into(),
            }
        );
    }

    #[test]
    fn default_paths_use_data_dir_and_ssh() {
        let hosts = KnownHosts::default_paths();
        assert!(hosts.own.ends_with("cargo/known_hosts"), "{:?}", hosts.own);
        assert_eq!(hosts.extra.len(), 1);
        assert!(hosts.extra[0].ends_with(".ssh/known_hosts"), "{:?}", hosts.extra);
    }
}
