// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

/// What the site manager sheet opens with.
struct SiteManagerRequest: Identifiable {
    let id = UUID()
    /// Site to select initially.
    var selectedSiteID: String?
    /// Create and select a new site on open.
    var createsSite = false
}

/// Window-wide state: saved sites and the one active connection.
@MainActor
@Observable
final class AppModel {
    var sites: SitesModel
    var connection: FfiConnection?
    var connectedSiteID: String?
    var isConnecting = false
    /// Shown as an alert in the main window.
    var errorMessage: String?

    /// Site waiting for a password or passphrase (`ConnectSheet`).
    var passwordPrompt: FfiSite?
    var siteManager: SiteManagerRequest?

    init(sites: SitesModel = SitesModel()) {
        self.sites = sites
    }

    /// Sidebar click: disconnect the active site, otherwise connect with the
    /// stored secret, asking for it only when none is stored (like Linux).
    func activate(_ site: FfiSite) async {
        if connectedSiteID == site.id {
            await disconnect()
            return
        }
        switch site.auth {
        case .agent:
            await connect(site, secret: nil)
        case .password, .keyFile:
            if let stored = sites.password(for: site.id) {
                await connect(site, secret: stored)
            } else {
                passwordPrompt = site
            }
        }
    }

    func connect(_ site: FfiSite, secret: String?) async {
        guard !isConnecting else { return }
        isConnecting = true
        defer { isConnecting = false }
        do {
            let new = try await FfiConnection.connect(site: site, secret: secret)
            if let old = connection {
                try? await old.disconnect()
            }
            connection = new
            connectedSiteID = site.id
        } catch {
            errorMessage = String(localized: "Connection failed: \(Self.message(for: error))")
        }
    }

    func disconnect() async {
        guard let old = connection else { return }
        connection = nil
        connectedSiteID = nil
        try? await old.disconnect()
    }

    /// The core's message without the enum case around it.
    static func message(for error: Error) -> String {
        switch error as? FfiError {
        case .Connection(let message), .Authentication(let message),
             .Io(let message), .Other(let message):
            return message
        case nil:
            return error.localizedDescription
        }
    }
}
