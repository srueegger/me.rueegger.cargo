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

    /// A drop that would copy a folder into itself or replace a folder
    /// with something inside it.
    struct Refusal: LocalizedError {
        let errorDescription: String?
    }

    /// Copy `urls` into `dir`, asking `ask` for every name that exists
    /// there; `cancel` stops the drop. A file dropped on its own folder is
    /// left alone; one that would land in its own tree, or replace a folder
    /// it is inside of, throws `Refusal`. The copying runs off the main
    /// thread.
    static func copy(_ urls: [URL], into dir: URL, ask: (String) async -> Choice) async throws {
        for source in urls {
            var destination = dir.appendingPathComponent(source.lastPathComponent)
            if destination.standardizedFileURL.path == source.standardizedFileURL.path {
                continue
            }
            let name = source.lastPathComponent
            // Any copy into the source's own tree never ends
            if isInside(dir, source) {
                throw Refusal(errorDescription: String(localized: "'\(name)' cannot be copied into itself"))
            }
            var replace = false
            if FileManager.default.fileExists(atPath: destination.path) {
                switch await ask(name) {
                case .replace:
                    // Replacing would delete the source first
                    if isInside(source, destination) {
                        throw Refusal(errorDescription: String(localized: "'\(name)' cannot be replaced by an item inside it"))
                    }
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

    /// `url` is `folder` or somewhere below it (symbolic links resolved).
    static func isInside(_ url: URL, _ folder: URL) -> Bool {
        let path = url.standardizedFileURL.resolvingSymlinksInPath().path
        let base = folder.standardizedFileURL.resolvingSymlinksInPath().path
        return path == base || path.hasPrefix(base.hasSuffix("/") ? base : base + "/")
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
