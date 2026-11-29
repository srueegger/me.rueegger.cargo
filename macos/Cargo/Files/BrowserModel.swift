// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

/// Entries to transfer and the two folders they go between.
struct TransferSelection: Equatable {
    var direction: FfiDirection
    var localDir: String
    var remoteDir: String
    var selection: [FfiSelection]
}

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
    /// Expands and queues a transfer; `nil` disables transfers.
    var onTransfer: ((TransferSelection) -> Void)?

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
        local.onDrop = { [weak self] drag in
            self?.drop(drag, on: .local) ?? false
        }
        local.onTransferSelected = { [weak self] in self?.upload() }
        local.canTransferSelected = { [weak self] in self?.canUpload ?? false }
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
        remote.onDrop = { [weak self] drag in
            self?.drop(drag, on: .remote) ?? false
        }
        remote.onTransferSelected = { [weak self] in self?.download() }
        remote.canTransferSelected = { [weak self] in self?.canDownload ?? false }
        remote.onFileDrop = { [weak self] urls in
            self?.upload(urls) ?? false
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

    var canUpload: Bool {
        canTransfer && !local.selectedNames.isEmpty
    }

    var canDownload: Bool {
        canTransfer && !(remote?.selectedNames.isEmpty ?? true)
    }

    func upload() {
        transfer(from: .local, local.selectedEntries)
    }

    func download() {
        if let remote {
            transfer(from: .remote, remote.selectedEntries)
        }
    }

    /// The selection (or an activated file) of one list goes to the other.
    func transfer(from side: Side, _ entries: [FfiEntry]) {
        guard let remote, canTransfer, !entries.isEmpty else { return }
        onTransfer?(TransferSelection(
            direction: side == .local ? .upload : .download,
            localDir: local.path,
            remoteDir: remote.path,
            selection: entries.map { FfiSelection(name: $0.name, isDir: $0.isDir) }
        ))
    }

    /// Entries dragged from the other list start a transfer into this one
    /// (`src/window/drag_drop.rs`).
    func drop(_ drag: EntryDrag, on side: Side) -> Bool {
        guard let remote, canTransfer, drag.side != side, !drag.names.isEmpty else { return false }
        let upload = drag.side == .local
        onTransfer?(TransferSelection(
            direction: upload ? .upload : .download,
            localDir: upload ? drag.path : local.path,
            remoteDir: upload ? remote.path : drag.path,
            selection: drag.selection
        ))
        return true
    }

    /// Files dropped from the Finder go into the remote folder: one transfer
    /// per parent folder, in the order the folders first appear.
    func upload(_ urls: [URL]) -> Bool {
        guard let remote, canTransfer, !urls.isEmpty else { return false }
        var groups: [(dir: String, selection: [FfiSelection])] = []
        for url in urls {
            let dir = url.deletingLastPathComponent().path
            let isDir = (try? url.resourceValues(forKeys: [.isDirectoryKey]))?.isDirectory ?? false
            let item = FfiSelection(name: url.lastPathComponent, isDir: isDir)
            if let index = groups.firstIndex(where: { $0.dir == dir }) {
                groups[index].selection.append(item)
            } else {
                groups.append((dir, [item]))
            }
        }
        for group in groups {
            onTransfer?(TransferSelection(
                direction: .upload,
                localDir: group.dir,
                remoteDir: remote.path,
                selection: group.selection
            ))
        }
        return true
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
