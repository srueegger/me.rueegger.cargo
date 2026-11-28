// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation

/// Files from the Finder dropped on the local list are copied into its folder.
@MainActor
enum LocalDrop {
    /// Answer for a name that exists in the destination folder.
    enum Choice {
        case replace, keepBoth, cancel
    }

    /// Copy `urls` into `dir`, asking `ask` for every name that exists
    /// there; `cancel` stops the drop. A file dropped on its own folder is
    /// left alone. The copying runs off the main thread.
    static func copy(_ urls: [URL], into dir: URL, ask: (String) async -> Choice) async throws {
        for source in urls {
            var destination = dir.appendingPathComponent(source.lastPathComponent)
            if destination.standardizedFileURL.path == source.standardizedFileURL.path {
                continue
            }
            var replace = false
            if FileManager.default.fileExists(atPath: destination.path) {
                switch await ask(source.lastPathComponent) {
                case .replace:
                    replace = true
                case .keepBoth:
                    destination = uniqueDestination(for: destination)
                case .cancel:
                    return
                }
            }
            try await copyItem(source, to: destination, replacing: replace)
        }
    }

    /// A replaced item is swapped in only once the copy is complete.
    @concurrent
    private static func copyItem(_ source: URL, to destination: URL, replacing: Bool) async throws {
        let fileManager = FileManager.default
        guard replacing else {
            try fileManager.copyItem(at: source, to: destination)
            return
        }
        let staging = destination.deletingLastPathComponent()
            .appendingPathComponent(".cargo-\(UUID().uuidString)-\(destination.lastPathComponent)")
        do {
            try fileManager.copyItem(at: source, to: staging)
            _ = try fileManager.replaceItemAt(destination, withItemAt: staging)
        } catch {
            try? fileManager.removeItem(at: staging)
            throw error
        }
    }
}
