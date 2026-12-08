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
    /// Opens a connection to a site (the real server outside tests).
    typealias Connector = @MainActor (FfiSite, String?) async throws -> FfiConnection
    /// Closes a connection nothing uses any more.
    typealias Closer = @Sendable (FfiConnection) async -> Void

    var sites: SitesModel
    let browser: BrowserModel
    let transfers: TransferQueueModel
    /// Server files open in an editor (`EditedFilesView`).
    let edits: EditSessionsModel
    /// SFTP server keys waiting for the user (`HostKeySheet`).
    let hostKeys: HostKeyModel
    var connection: FfiConnection?
    var connectedSiteID: String?
    var isConnecting = false
    /// Shown as an alert in the main window.
    var errorMessage: String?

    /// Site waiting for a password or passphrase (`ConnectSheet`).
    var passwordPrompt: FfiSite?
    var siteManager: SiteManagerRequest?

    @ObservationIgnored private let connector: Connector
    @ObservationIgnored private let closer: Closer
    /// Released while a connect was running; closed once it has finished.
    @ObservationIgnored private var pendingClose: [FfiConnection] = []

    init(
        sites: SitesModel = SitesModel(),
        browser: BrowserModel = BrowserModel(),
        transfers: TransferQueueModel = TransferQueueModel(),
        edits: EditSessionsModel = EditSessionsModel(),
        hostKeys: HostKeyModel = HostKeyModel(),
        connector: Connector? = nil,
        closer: @escaping Closer = { connection in
            try? await connection.disconnect()
        }
    ) {
        self.sites = sites
        self.browser = browser
        self.transfers = transfers
        self.edits = edits
        self.hostKeys = hostKeys
        // Each connection's queue also carries its edit sessions
        transfers.edits = edits
        // The real server; unknown or changed SFTP keys are asked in the window
        self.connector = connector ?? { site, secret in
            try await FfiConnection.connect(site: site, secret: secret, verifier: HostKeyBridge(model: hostKeys))
        }
        self.closer = closer
        browser.onConnectionError = { [weak self] message, connection in
            Task { await self?.handleConnectionError(message, from: connection) }
        }
        browser.onTransfer = { [weak self] selection in
            // The connection belongs to the selection: one switched before
            // the task runs must not get it
            guard let self, let connection = self.connection else { return }
            Task { await self.transfer(selection, on: connection) }
        }
        transfers.onReload = { [weak self] direction in
            self?.reloadAfterTransfer(direction)
        }
        transfers.onRelease = { [weak self] connection in
            self?.close(connection)
        }
        edits.onError = { [weak self] message in
            self?.errorMessage = String(localized: "Error: \(message)")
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

    /// Like Linux, the old connection is only detached: a round still
    /// running in its queue keeps it until the round ends
    /// (`transfers.onRelease`), and closing it never delays this connect.
    func connect(_ site: FfiSite, secret: String?) async {
        guard !isConnecting else { return }
        // Switching sites ends the edit sessions as disconnecting does
        if connection != nil, !(await edits.confirmEnd()) {
            return
        }
        guard !isConnecting else { return }
        isConnecting = true
        defer {
            isConnecting = false
            let released = pendingClose
            pendingClose = []
            released.forEach(close)
        }
        do {
            let new = try await connector(site, secret)
            browser.detach()
            transfers.detach()
            connection = new
            transfers.attach(new)
            connectedSiteID = site.id
            showFiles(of: site, on: new)
        } catch {
            errorMessage = String(localized: "Connection failed: \(Self.message(for: error))")
        }
    }

    /// Detach the connection; its queue releases it (see `connect`).
    /// Unsent changes of edited files are asked about first: "Cancel"
    /// stays connected, "Upload" sends them over the detached queue.
    func disconnect() async {
        guard let current = connection else { return }
        guard await edits.confirmEnd(), connection === current else { return }
        detachConnection()
    }

    /// Without asking: unsent edits stay as "Disconnected" (connection lost).
    private func detachConnection() {
        browser.detach()
        transfers.detach()
        connection = nil
        connectedSiteID = nil
    }

    /// Close a connection nothing uses any more, in the background; during
    /// a connect only after it has finished.
    private func close(_ connection: FfiConnection) {
        guard !isConnecting else {
            pendingClose.append(connection)
            return
        }
        let closer = closer
        Task.detached { await closer(connection) }
    }

    /// A failed remote listing means the connection is gone (Linux:
    /// `connection-error` → disconnect). Errors of a connection that is no
    /// longer the current one are ignored. Edited files with unsent
    /// changes stay, "Disconnected", for an upload after reconnecting.
    func handleConnectionError(_ message: String, from failed: FfiConnection) async {
        guard let connection, connection === failed else { return }
        errorMessage = String(localized: "Error: \(message)")
        detachConnection()
    }

    /// Expand folders and queue the files (`enqueue_items` on Linux) on the
    /// connection the selection was made for. If that is no longer the
    /// current one (switched before or during the expansion), nothing is
    /// queued.
    func transfer(_ selection: TransferSelection, on connection: FfiConnection) async {
        // Expanding creates destination folders: not on a replaced server
        guard connection === self.connection else { return }
        let requests = await connection.expand(
            selection: selection.selection,
            localDir: selection.localDir,
            remoteDir: selection.remoteDir,
            direction: selection.direction
        )
        _ = transfers.enqueue(requests, for: connection)
    }

    /// A remote entry dragged into the Finder: download it to a free name
    /// next to `url` (no conflict question), at the front of the queue, and
    /// return once all its files are done. Throws the first failure.
    func writePromise(_ entry: FfiSelection, remoteDir: String, to url: URL, on connection: FfiConnection) async throws {
        guard connection === self.connection else {
            throw TransferFailure(message: String(localized: "Not connected to a server"))
        }
        let destination = uniqueDestination(for: url)
        let remotePath = joinRemote(dir: remoteDir, name: entry.name)
        let requests: [FfiTransferRequest]
        if entry.isDir {
            // The folder's contents go into the free name
            try FileManager.default.createDirectory(at: destination, withIntermediateDirectories: true)
            let children = try await connection.listDir(path: remotePath)
            requests = await connection.expand(
                selection: children.map { FfiSelection(name: $0.name, isDir: $0.isDir) },
                localDir: destination.path,
                remoteDir: remotePath,
                direction: .download
            )
        } else {
            requests = [FfiTransferRequest(
                filename: entry.name,
                localPath: destination.path,
                remotePath: remotePath,
                direction: .download
            )]
        }
        switch await transfers.enqueueFrontAndWait(requests, for: connection) {
        case .completed:
            return
        case .failed(let message):
            throw TransferFailure(message: message)
        case .notQueued:
            throw TransferFailure(message: String(localized: "Not connected to a server"))
        }
    }

    /// Reload the list a finished transfer wrote into.
    private func reloadAfterTransfer(_ direction: FfiDirection) {
        let list = direction == .upload ? browser.remote : browser.local
        if let list {
            Task { await list.reload() }
        }
    }

    /// Remote list at the site's remote folder or the server's start
    /// folder; local list at the site's local folder if it exists.
    private func showFiles(of site: FfiSite, on connection: FfiConnection) {
        let remoteDir = site.remoteDir.flatMap { $0.isEmpty ? nil : $0 } ?? connection.currentDir()
        let remote = FileListModel(side: .remote, source: RemoteSource(connection: connection), path: remoteDir)
        remote.operations = RemoteOperations(connection: connection)
        remote.onEdit = { [weak self, weak remote] entry in
            guard let self, let remote, connection === self.connection else { return }
            if self.edits.edit(remotePath: joinRemote(dir: remote.path, name: entry.name)) != nil {
                // The download shows in the queue
                self.transfers.isRevealed = true
            }
        }
        remote.onPromise = { [weak self] entry, dir, url in
            guard let self else { throw CancellationError() }
            try await self.writePromise(entry, remoteDir: dir, to: url, on: connection)
        }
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
        case .HostKeyRejected:
            return String(localized: "Server key not confirmed")
        case .HostKeyRevoked:
            return String(localized: "Server key revoked")
        case nil:
            return error.localizedDescription
        }
    }
}
