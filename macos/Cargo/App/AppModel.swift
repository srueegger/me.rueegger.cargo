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

/// What activating a sidebar row does (like `src/window/sidebar.rs`).
enum SiteActivation: Equatable {
    case connect(secret: String?)
    case promptForSecret
    case disconnect

    /// The active site disconnects; agent sites connect directly; password
    /// and key-file sites use the stored secret or ask for one.
    static func decide(
        site: FfiSite,
        connectedSiteID: String?,
        storedSecret: @autoclosure () -> String?
    ) -> SiteActivation {
        if connectedSiteID == site.id {
            return .disconnect
        }
        switch site.auth {
        case .agent:
            return .connect(secret: nil)
        case .password, .keyFile:
            if let secret = storedSecret() {
                return .connect(secret: secret)
            }
            return .promptForSecret
        }
    }
}

/// Window-wide state: saved sites and the one active connection.
@MainActor
@Observable
final class AppModel {
    var sites: SitesModel
    let browser: BrowserModel
    var connection: FfiConnection?
    var connectedSiteID: String?
    var isConnecting = false
    /// Shown as an alert in the main window.
    var errorMessage: String?

    /// Site waiting for a password or passphrase (`ConnectSheet`).
    var passwordPrompt: FfiSite?
    var siteManager: SiteManagerRequest?

    init(sites: SitesModel = SitesModel(), browser: BrowserModel = BrowserModel()) {
        self.sites = sites
        self.browser = browser
        browser.onConnectionError = { [weak self] message, connection in
            Task { await self?.handleConnectionError(message, from: connection) }
        }
    }

    /// Sidebar activation: disconnect the active site, otherwise connect
    /// with the stored secret, asking for it only when none is stored.
    func activate(_ site: FfiSite) async {
        let action = SiteActivation.decide(
            site: site,
            connectedSiteID: connectedSiteID,
            storedSecret: sites.password(for: site.id)
        )
        switch action {
        case .disconnect:
            await disconnect()
        case .connect(let secret):
            await connect(site, secret: secret)
        case .promptForSecret:
            passwordPrompt = site
        }
    }

    func connect(_ site: FfiSite, secret: String?) async {
        guard !isConnecting else { return }
        isConnecting = true
        defer { isConnecting = false }
        do {
            let new = try await FfiConnection.connect(site: site, secret: secret)
            // Switch synchronously before awaiting the old connection, so
            // nothing of it is attached while it shuts down
            let old = connection
            browser.detach()
            connection = new
            connectedSiteID = site.id
            showFiles(of: site, on: new)
            if let old {
                try? await old.disconnect()
            }
        } catch {
            errorMessage = String(localized: "Connection failed: \(Self.message(for: error))")
        }
    }

    func disconnect() async {
        guard let old = connection else { return }
        browser.detach()
        connection = nil
        connectedSiteID = nil
        try? await old.disconnect()
    }

    /// A failed remote listing means the connection is gone (Linux:
    /// `connection-error` → disconnect). Errors of a connection that is no
    /// longer the current one are ignored.
    func handleConnectionError(_ message: String, from failed: FfiConnection) async {
        guard let connection, connection === failed else { return }
        errorMessage = String(localized: "Error: \(message)")
        await disconnect()
    }

    /// Remote list at the site's remote folder or the server's start
    /// folder; local list at the site's local folder if it exists.
    private func showFiles(of site: FfiSite, on connection: FfiConnection) {
        let remoteDir = site.remoteDir.flatMap { $0.isEmpty ? nil : $0 } ?? connection.currentDir()
        let remote = FileListModel(side: .remote, source: RemoteSource(connection: connection), path: remoteDir)
        browser.attach(remote, connection: connection)
        Task { await remote.reload() }
        if let localDir = site.localDir, !localDir.isEmpty, BrowserModel.isDirectory(localDir) {
            let local = browser.local
            Task { await local.navigate(to: localDir) }
        }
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
