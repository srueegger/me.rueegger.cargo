// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

/// Where a file list reads its directories from.
protocol DirectorySource: Sendable {
    func list(_ path: String, showHidden: Bool) async throws -> [FfiEntry]
    /// The file at `path` as a local file Quick Look can show.
    func previewURL(for path: String) async throws -> URL
}

extension DirectorySource {
    func previewURL(for path: String) async throws -> URL {
        URL(fileURLWithPath: path)
    }
}

/// The Mac's own file system, read off the main thread.
struct LocalSource: DirectorySource {
    @concurrent
    func list(_ path: String, showHidden: Bool) async throws -> [FfiEntry] {
        try listLocalDir(path: path, showHidden: showHidden)
    }
}

/// The server of an open connection.
struct RemoteSource: DirectorySource {
    let connection: FfiConnection

    func list(_ path: String, showHidden: Bool) async throws -> [FfiEntry] {
        try await connection.listDir(path: path)
    }

    /// Downloaded into the preview cache (not via the queue).
    func previewURL(for path: String) async throws -> URL {
        let url = try PreviewCache.newLocation(named: (path as NSString).lastPathComponent)
        try await connection.download(remote: path, local: url.path)
        return url
    }
}

enum Side: String, Sendable, Codable {
    case local, remote
}

/// One level of the table's sort order.
struct SortKey: Equatable, Sendable {
    enum Column: String, Sendable {
        case name, size, modified, permissions
    }

    var column: Column
    var ascending: Bool
}

/// A user navigation that synchronized browsing repeats in the other list
/// (`SyncEvent` in `src/file_panel.rs`).
enum NavigationEvent: Equatable, Sendable {
    case enter(String)
    case up
}

/// Contents of one file list, like `FilePanel` in `src/file_panel.rs`.
@MainActor
@Observable
final class FileListModel {
    let side: Side
    var path: String
    var entries: [FfiEntry] = []
    var sort: [SortKey] = [SortKey(column: .name, ascending: true)]
    var showHidden = false
    var status = ""
    /// Names of the rows selected in the table.
    var selectedNames: Set<String> = []

    /// A remote listing failed; the window disconnects as on Linux.
    @ObservationIgnored var onConnectionError: ((String) -> Void)?
    /// A file (not a folder) was double-clicked or opened with Return.
    @ObservationIgnored var onActivateFile: ((FfiEntry) -> Void)?
    /// Entries of the other list were dropped here; true if accepted.
    @ObservationIgnored var onDrop: ((EntryDrag) -> Bool)?
    /// Files from the Finder were dropped here; true if accepted.
    @ObservationIgnored var onFileDrop: (([URL]) -> Bool)?
    /// Writes a row dragged into the Finder (entry, its folder, destination).
    @ObservationIgnored var onPromise: (@MainActor @Sendable (FfiSelection, String, URL) async throws -> Void)?
    /// The user entered a folder or went up (not for `navigate(to:)`).
    @ObservationIgnored var onNavigate: ((NavigationEvent) -> Void)?
    /// The context menu's Upload or Download: sends the selection to the other list.
    @ObservationIgnored var onTransferSelected: (() -> Void)?
    /// Whether `onTransferSelected` can do something now.
    @ObservationIgnored var canTransferSelected: (() -> Bool)?
    /// The context menu's "Edit" for one server file (remote lists only).
    @ObservationIgnored var onEdit: ((FfiEntry) -> Void)?
    /// Rename, delete, permissions and new folder of this list; the Mac
    /// itself for a local list, the connection's server for a remote one.
    @ObservationIgnored var operations: (any FileOperations)?

    @ObservationIgnored private let source: any DirectorySource
    /// Bumped on every load; only the newest result is shown.
    @ObservationIgnored private var generation = 0
    /// Downloaded previews by path, size and date.
    @ObservationIgnored private var previews: [String: URL] = [:]

    init(side: Side, source: any DirectorySource, path: String) {
        self.side = side
        self.source = source
        self.path = path
        self.operations = side == .local ? LocalOperations() : nil
    }

    var selectedEntries: [FfiEntry] {
        entries.filter { selectedNames.contains($0.name) }
    }

    func navigate(to newPath: String) async {
        if newPath != path {
            path = newPath
            entries = []
            selectedNames = []
        }
        await reload()
    }

    func enter(_ name: String) async {
        onNavigate?(.enter(name))
        await navigate(to: Self.child(name, of: path))
    }

    func up() async {
        guard let parent = Self.parent(of: path) else { return }
        onNavigate?(.up)
        await navigate(to: parent)
    }

    /// Folders open, files go to `onActivateFile`.
    func activate(_ entry: FfiEntry) async {
        if entry.isDir {
            await enter(entry.name)
        } else {
            onActivateFile?(entry)
        }
    }

    func reload() async {
        generation += 1
        let current = generation
        status = String(localized: "Loading…")
        do {
            let listed = try await source.list(path, showHidden: showHidden)
            guard current == generation else { return }
            entries = showHidden ? listed : listed.filter { !$0.name.hasPrefix(".") }
            status = String(localized: "\(entries.count) items")
        } catch {
            guard current == generation else { return }
            let message = AppModel.message(for: error)
            entries = []
            status = String(localized: "Error: \(message)")
            if side == .remote {
                onConnectionError?(message)
            }
        }
    }

    /// Remote files above this size are not downloaded for Quick Look.
    static let previewSizeLimit: UInt64 = 50 * 1024 * 1024

    /// `entries` of this folder as local files for Quick Look. Remote files
    /// are downloaded first (once per version), with "Loading…" in the
    /// status line; remote folders and files above `previewSizeLimit` are
    /// left out. Stops before the next download once the task is cancelled
    /// or `isCurrent` says the selection was replaced; a preview finished
    /// for a replaced selection is deleted again.
    func previewURLs(for entries: [FfiEntry], isCurrent: () -> Bool = { true }) async -> [URL] {
        let dir = path
        guard side == .remote else {
            return entries.map { URL(fileURLWithPath: Self.child($0.name, of: dir)) }
        }
        let folderless = entries.filter { !$0.isDir }
        let files = folderless.filter { $0.size <= Self.previewSizeLimit }
        let tooLarge = files.count < folderless.count
        let keys = files.map { "\(Self.child($0.name, of: dir))\u{0}\($0.size)\u{0}\($0.modified ?? 0)" }
        let loading = String(localized: "Loading…")
        let previous = status
        if keys.contains(where: { previews[$0] == nil }) {
            status = loading
        }
        var urls: [URL] = []
        var failure: String?
        var stale = false
        for (file, key) in zip(files, keys) {
            if let cached = previews[key] {
                urls.append(cached)
                continue
            }
            guard !Task.isCancelled, isCurrent() else {
                stale = true
                break
            }
            do {
                let url = try await source.previewURL(for: Self.child(file.name, of: dir))
                guard !Task.isCancelled, isCurrent() else {
                    PreviewCache.remove(url)
                    stale = true
                    break
                }
                previews[key] = url
                urls.append(url)
            } catch {
                failure = AppModel.message(for: error)
            }
        }
        // Only if nothing else (a reload) took the status line meanwhile
        if status == loading || (tooLarge && status == previous) {
            if let failure {
                status = String(localized: "Error: \(failure)")
            } else if tooLarge, !stale {
                status = String(localized: "File too large for preview")
            } else {
                status = previous
            }
        }
        return stale ? [] : urls
    }

    /// Folders first, then by the sort keys in order, then by name.
    func sorted() -> [FfiEntry] {
        // Local copies: every access to an observed property goes through
        // the observation registrar, far too slow inside the comparator
        let entries = entries
        let keys = sort
        let names = entries.map { $0.name.lowercased() }
        let folders = entries.map(\.isDir)

        /// Whether `a` sorts before `b` in ascending order; `nil` if equal.
        func before(_ a: Int, _ b: Int, by column: SortKey.Column) -> Bool? {
            switch column {
            case .name:
                return names[a] == names[b] ? nil : names[a] < names[b]
            case .size:
                let left = entries[a].size, right = entries[b].size
                return left == right ? nil : left < right
            case .modified:
                let left = entries[a].modified ?? 0, right = entries[b].modified ?? 0
                return left == right ? nil : left < right
            case .permissions:
                let left = entries[a].permissions ?? "", right = entries[b].permissions ?? ""
                return left == right ? nil : left < right
            }
        }

        let order = entries.indices.sorted { a, b in
            if folders[a] != folders[b] {
                return folders[a]
            }
            // Index loop instead of `for in`: much cheaper in Debug builds
            var index = 0
            while index < keys.count {
                if let ascending = before(a, b, by: keys[index].column) {
                    return ascending == keys[index].ascending
                }
                index += 1
            }
            return names[a] < names[b]
        }
        return order.map { entries[$0] }
    }

    /// `dir` and `name` joined with exactly one `/`.
    static func child(_ name: String, of dir: String) -> String {
        joinRemote(dir: dir, name: name)
    }

    /// Parent folder, `nil` at `/` (same rule as `navigate_up` on Linux).
    static func parent(of path: String) -> String? {
        var trimmed = path
        while trimmed.count > 1, trimmed.hasSuffix("/") {
            trimmed.removeLast()
        }
        guard trimmed != "/", !trimmed.isEmpty else { return nil }
        guard let slash = trimmed.lastIndex(of: "/") else { return "/" }
        let parent = String(trimmed[..<slash])
        return parent.isEmpty ? "/" : parent
    }
}
