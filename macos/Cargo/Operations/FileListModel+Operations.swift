// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation

/// The context menu's operations (`src/window/file_operations.rs`). Each
/// runs on the operations of this very list, so a list of an earlier
/// connection never touches the new one. Afterwards the list reloads and
/// the status line says how it went (the Linux toast).
extension FileListModel {
    func makeFolder(named name: String) async {
        guard let operations else { return }
        let target = Self.child(name, of: path)
        do {
            try await operations.makeDirectory(target)
        } catch {
            await finish(String(localized: "Create folder failed: \(AppModel.message(for: error))"))
            return
        }
        await finish(String(localized: "Folder created"))
    }

    func rename(_ entry: FfiEntry, to newName: String) async {
        guard let operations else { return }
        let dir = path
        do {
            try await operations.rename(from: Self.child(entry.name, of: dir), to: Self.child(newName, of: dir))
        } catch {
            await finish(String(localized: "Rename failed: \(AppModel.message(for: error))"))
            return
        }
        selectedNames = [newName]
        await finish(String(localized: "Renamed successfully"))
    }

    /// Every entry is tried; the failures are listed together.
    func delete(_ entries: [FfiEntry]) async {
        guard let operations else { return }
        let dir = path
        var errors: [String] = []
        for entry in entries {
            do {
                try await operations.delete(Self.child(entry.name, of: dir), isDir: entry.isDir)
            } catch {
                errors.append("\(entry.name): \(AppModel.message(for: error))")
            }
        }
        if errors.isEmpty {
            await finish(String(localized: "Deleted successfully"))
        } else {
            await finish(String(localized: "Delete failed: \(errors.joined(separator: ", "))"))
        }
    }

    func setPermissions(_ entries: [FfiEntry], mode: UInt32, recursive: Bool) async {
        guard let operations else { return }
        let dir = path
        var errors: [String] = []
        for entry in entries {
            do {
                try await operations.setPermissions(
                    Self.child(entry.name, of: dir),
                    mode: mode,
                    recursive: recursive && entry.isDir
                )
            } catch {
                errors.append(AppModel.message(for: error))
            }
        }
        if errors.isEmpty {
            await finish(String(localized: "Permissions changed"))
        } else {
            await finish(String(localized: "Change permissions failed: \(errors.joined(separator: ", "))"))
        }
    }

    private func finish(_ message: String) async {
        await reload()
        status = message
    }
}
