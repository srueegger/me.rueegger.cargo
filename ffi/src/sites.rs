// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Site profiles and `sites.json`.

use std::path::PathBuf;

use cargo_core::sites::{AuthMethodType, SerializableProtocol, SiteProfile, SiteStore};

use crate::FfiError;

/// Overrides the location of `sites.json` (a full file path), e.g. for tests.
const SITES_PATH_ENV: &str = "CARGO_SITES_PATH";

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiProtocol {
    Ftp,
    Ftps,
    Sftp,
}

/// How a site authenticates. Passwords and passphrases are never stored here.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiAuthKind {
    Password,
    KeyFile { path: String },
    Agent,
}

/// A saved site, mirroring [`SiteProfile`].
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiSite {
    pub id: String,
    pub name: String,
    pub protocol: FfiProtocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: FfiAuthKind,
    pub local_dir: Option<String>,
    pub remote_dir: Option<String>,
    pub sync_browsing: bool,
}

impl From<SiteProfile> for FfiSite {
    fn from(p: SiteProfile) -> Self {
        Self {
            id: p.id,
            name: p.name,
            protocol: match p.protocol {
                SerializableProtocol::Ftp => FfiProtocol::Ftp,
                SerializableProtocol::Ftps => FfiProtocol::Ftps,
                SerializableProtocol::Sftp => FfiProtocol::Sftp,
            },
            host: p.host,
            port: p.port,
            username: p.username,
            auth: match p.auth_method {
                AuthMethodType::Password => FfiAuthKind::Password,
                AuthMethodType::KeyFile { path } => FfiAuthKind::KeyFile { path },
                AuthMethodType::Agent => FfiAuthKind::Agent,
            },
            local_dir: p.local_dir,
            remote_dir: p.remote_dir,
            sync_browsing: p.sync_browsing,
        }
    }
}

impl From<FfiSite> for SiteProfile {
    fn from(s: FfiSite) -> Self {
        Self {
            id: s.id,
            name: s.name,
            protocol: match s.protocol {
                FfiProtocol::Ftp => SerializableProtocol::Ftp,
                FfiProtocol::Ftps => SerializableProtocol::Ftps,
                FfiProtocol::Sftp => SerializableProtocol::Sftp,
            },
            host: s.host,
            port: s.port,
            username: s.username,
            auth_method: match s.auth {
                FfiAuthKind::Password => AuthMethodType::Password,
                FfiAuthKind::KeyFile { path } => AuthMethodType::KeyFile { path },
                FfiAuthKind::Agent => AuthMethodType::Agent,
            },
            local_dir: s.local_dir,
            remote_dir: s.remote_dir,
            sync_browsing: s.sync_browsing,
        }
    }
}

/// `$CARGO_SITES_PATH`, or the core's default location.
fn sites_path() -> PathBuf {
    std::env::var_os(SITES_PATH_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(SiteStore::default_path)
}

/// All saved sites; empty if `sites.json` is missing or unreadable.
#[uniffi::export]
pub fn load_sites() -> Vec<FfiSite> {
    SiteStore::load_from(&sites_path())
        .sites
        .into_iter()
        .map(FfiSite::from)
        .collect()
}

/// Replace all saved sites.
#[uniffi::export]
pub fn save_sites(sites: Vec<FfiSite>) -> Result<(), FfiError> {
    let store = SiteStore {
        sites: sites.into_iter().map(SiteProfile::from).collect(),
    };
    store
        .save_to(&sites_path())
        .map_err(|e| FfiError::Io(e.to_string()))
}

/// A fresh site with a new id and the core's defaults (SFTP, port 22).
#[uniffi::export]
pub fn new_site() -> FfiSite {
    SiteProfile::new().into()
}
