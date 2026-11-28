// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

/// The two file lists side by side and synchronized browsing between them
/// (`src/window/sync_nav.rs`).
@MainActor
@Observable
final class BrowserModel {
    let local: FileListModel
    /// Present while connected.
    private(set) var remote: FileListModel?
    var syncNavigation = false
    private(set) var showHidden = false

    /// A remote listing of that connection failed (the connection is gone).
    @ObservationIgnored var onConnectionError: ((String, FfiConnection) -> Void)?
    /// Uploads entries of the local list or downloads entries of the remote
    /// list; set by the transfer queue (Task 7). `nil` disables transfers.
    var onTransfer: ((Side, [FfiEntry]) -> Void)?

    init(local: FileListModel = FileListModel(
        side: .local,
        source: LocalSource(),
        path: FileManager.default.homeDirectoryForCurrentUser.path
    )) {
        self.local = local
        local.onNavigate = { [weak self] event in
            self?.follow(event, from: .local)
        }
        local.onActivateFile = { [weak self] entry in
            self?.transfer(from: .local, [entry])
        }
    }

    /// Show the remote list of `connection`; its listing errors are
    /// reported together with that connection.
    func attach(_ remote: FileListModel, connection: FfiConnection) {
        remote.showHidden = showHidden
        remote.onNavigate = { [weak self] event in
            self?.follow(event, from: .remote)
        }
        remote.onActivateFile = { [weak self] entry in
            self?.transfer(from: .remote, [entry])
        }
        remote.onConnectionError = { [weak self, weak remote] message in
            // A list from an earlier connection no longer counts
            guard let self, let remote, self.remote === remote else { return }
            self.onConnectionError?(message, connection)
        }
        self.remote = remote
    }

    func detach() {
        remote = nil
    }

    var canTransfer: Bool {
        remote != nil && onTransfer != nil
    }

    /// The selection (or an activated file) of one list goes to the other.
    func transfer(from side: Side, _ entries: [FfiEntry]) {
        guard canTransfer, !entries.isEmpty else { return }
        onTransfer?(side, entries)
    }

    func setShowHidden(_ show: Bool) async {
        guard show != showHidden else { return }
        showHidden = show
        local.showHidden = show
        remote?.showHidden = show
        await reload()
    }

    func reload() async {
        async let localDone: Void = local.reload()
        if let remote {
            await remote.reload()
        }
        await localDone
    }

    /// Repeat a navigation of one list in the other. Following uses
    /// `navigate(to:)`, which does not report back, so the lists never
    /// bounce events between them.
    private func follow(_ event: NavigationEvent, from side: Side) {
        guard syncNavigation, let remote else { return }
        let follower = side == .local ? remote : local
        let target: String?
        switch event {
        case .enter(let name):
            let path = FileListModel.child(name, of: follower.path)
            if follower.side == .local && !Self.isDirectory(path) {
                local.status = String(localized: "Directory ‘\(name)’ not found locally")
                return
            }
            target = path
        case .up:
            target = FileListModel.parent(of: follower.path)
        }
        guard let target else { return }
        Task { await follower.navigate(to: target) }
    }

    static func isDirectory(_ path: String) -> Bool {
        var isDir: ObjCBool = false
        return FileManager.default.fileExists(atPath: path, isDirectory: &isDir) && isDir.boolValue
    }
}
