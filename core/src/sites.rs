// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::protocol::{AuthMethod, ConnectionConfig, ProtocolType};

/// Protocol type that can be serialized to/from JSON.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SerializableProtocol {
    Ftp,
    Ftps,
    Sftp,
}

impl From<SerializableProtocol> for ProtocolType {
    fn from(p: SerializableProtocol) -> Self {
        match p {
            SerializableProtocol::Ftp => ProtocolType::Ftp,
            SerializableProtocol::Ftps => ProtocolType::Ftps,
            SerializableProtocol::Sftp => ProtocolType::Sftp,
        }
    }
}

impl From<ProtocolType> for SerializableProtocol {
    fn from(p: ProtocolType) -> Self {
        match p {
            ProtocolType::Ftp => SerializableProtocol::Ftp,
            ProtocolType::Ftps => SerializableProtocol::Ftps,
            ProtocolType::Sftp => SerializableProtocol::Sftp,
        }
    }
}

/// Authentication method type for serialization. Passwords are never stored.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum AuthMethodType {
    Password,
    KeyFile { path: String },
    Agent,
}

/// A saved server connection profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteProfile {
    pub id: String,
    pub name: String,
    pub protocol: SerializableProtocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth_method: AuthMethodType,
    #[serde(default)]
    pub local_dir: Option<String>,
    #[serde(default)]
    pub remote_dir: Option<String>,
    #[serde(default)]
    pub sync_browsing: bool,
}

impl SiteProfile {
    pub fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::from("New Site"),
            protocol: SerializableProtocol::Sftp,
            host: String::new(),
            port: 22,
            username: String::new(),
            auth_method: AuthMethodType::Password,
            local_dir: None,
            remote_dir: None,
            sync_browsing: false,
        }
    }

    /// Convert to a ConnectionConfig for the protocol layer.
    /// The password/passphrase must be supplied separately (never stored on disk).
    pub fn to_connection_config(&self, password: Option<String>) -> ConnectionConfig {
        let auth = match &self.auth_method {
            AuthMethodType::Password => AuthMethod::Password(password.unwrap_or_default()),
            AuthMethodType::KeyFile { path } => AuthMethod::KeyFile {
                path: path.clone(),
                passphrase: password,
            },
            AuthMethodType::Agent => AuthMethod::Agent,
        };
        ConnectionConfig {
            protocol: self.protocol.into(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            auth,
        }
    }
}

/// Persistent storage for all saved site profiles.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SiteStore {
    pub sites: Vec<SiteProfile>,
}

impl SiteStore {
    /// Default location of `sites.json`: `cargo/sites.json` in the user data
    /// directory. On Linux this is `$XDG_DATA_HOME` (inside the Flatpak
    /// `~/.var/app/me.rueegger.cargo/data`), the same place GLib's
    /// `user_data_dir()` points to; on macOS `~/Library/Application Support`.
    pub fn default_path() -> PathBuf {
        let mut path = dirs::data_dir().unwrap_or_else(|| PathBuf::from("."));
        path.push("cargo");
        path.push("sites.json");
        path
    }

    /// Load profiles from the default location.
    pub fn load() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Save profiles to the default location.
    pub fn save(&self) -> std::result::Result<(), Box<dyn std::error::Error>> {
        self.save_to(&Self::default_path())
    }

    /// Load profiles from `path`. Returns an empty store if the file doesn't exist.
    pub fn load_from(path: &Path) -> Self {
        if !path.exists() {
            return Self::default();
        }
        match std::fs::read_to_string(path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
            Err(e) => {
                log::warn!("Failed to load sites.json: {}", e);
                Self::default()
            }
        }
    }

    /// Save profiles to `path`, creating the directory if needed.
    pub fn save_to(&self, path: &Path) -> std::result::Result<(), Box<dyn std::error::Error>> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json)?;
        Ok(())
    }

    pub fn add(&mut self, profile: SiteProfile) {
        self.sites.push(profile);
    }

    pub fn remove(&mut self, id: &str) {
        self.sites.retain(|s| s.id != id);
    }

    pub fn find(&self, id: &str) -> Option<&SiteProfile> {
        self.sites.iter().find(|s| s.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut SiteProfile> {
        self.sites.iter_mut().find(|s| s.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrip_keeps_profiles_and_skips_passwords() {
        let dir = std::env::temp_dir().join(format!("cargo-sites-{}", uuid::Uuid::new_v4()));
        let path = dir.join("cargo").join("sites.json");

        let mut profile = SiteProfile::new();
        profile.name = "Test".into();
        profile.host = "example.org".into();
        profile.auth_method = AuthMethodType::KeyFile { path: "/k".into() };
        let id = profile.id.clone();

        let mut store = SiteStore::default();
        store.add(profile);
        store.save_to(&path).unwrap();

        let json = std::fs::read_to_string(&path).unwrap();
        assert!(!json.to_lowercase().contains("passphrase"));

        let loaded = SiteStore::load_from(&path);
        let site = loaded.find(&id).expect("profile loaded");
        assert_eq!(site.host, "example.org");
        assert_eq!(site.auth_method, AuthMethodType::KeyFile { path: "/k".into() });

        assert!(SiteStore::load_from(&dir.join("missing.json")).sites.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
