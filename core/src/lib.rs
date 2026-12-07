// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Toolkit-independent core of Cargo.
//!
//! Everything in this crate works without GTK or GLib, so it can be shared
//! between the GNOME app and other frontends:
//!
//! - [`protocol`]: FTP, FTPS and SFTP behind the [`protocol::Protocol`] trait
//! - [`connection`]: [`connection::ConnectionHandle`], which runs protocol
//!   operations on a shared tokio runtime and hands results back through
//!   executor-agnostic channels
//! - [`edit`]: editing remote files in the user's editor
//!   ([`edit::EditSessions`]): when to upload a save, foreign changes
//! - [`sites`]: saved site profiles (`sites.json`)
//! - [`transfer`]: the transfer queue ([`transfer::TransferQueue`]),
//!   folder expansion and decisions for existing destinations
//! - [`local`]: local directory listings
//! - [`host_keys`]: SFTP server keys (`known_hosts`) and their confirmation
//! - [`format`]: human-readable sizes

pub mod connection;
pub mod edit;
pub mod format;
pub mod host_keys;
pub mod local;
pub mod protocol;
pub mod sites;
pub mod transfer;

#[cfg(any(test, feature = "test-support"))]
pub mod testing;
