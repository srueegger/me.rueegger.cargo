// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation

/// Permission string to octal mode, same rules as `parse_permissions` in
/// `src/dialogs/chmod_dialog.rs`: an octal number (file type bits dropped),
/// "rwxr-xr-x" or "drwxr-xr-x"; anything else, and empty, gives 0o644.
func parsePermissions(_ permissions: String) -> UInt32 {
    if permissions.isEmpty {
        return 0o644
    }
    if let mode = UInt32(permissions, radix: 8) {
        return mode & 0o7777
    }
    let bytes = Array(permissions.utf8)
    let rwx: ArraySlice<UInt8>
    if bytes.count == 10 {
        rwx = bytes[1...]
    } else if bytes.count >= 9 {
        rwx = bytes[..<9]
    } else {
        return 0o644
    }
    let c = Array(rwx)
    var mode: UInt32 = 0
    func set(_ index: Int, _ chars: [Character], _ bit: UInt32) {
        if chars.contains(Character(UnicodeScalar(c[index]))) { mode |= bit }
    }
    set(0, ["r"], 0o400)
    set(1, ["w"], 0o200)
    set(2, ["x", "s"], 0o100)
    set(3, ["r"], 0o040)
    set(4, ["w"], 0o020)
    set(5, ["x", "s"], 0o010)
    set(6, ["r"], 0o004)
    set(7, ["w"], 0o002)
    set(8, ["x", "t"], 0o001)
    return mode
}

/// What the context menus do to files of one list: on the Mac itself or on
/// the server of one connection.
protocol FileOperations: Sendable {
    func makeDirectory(_ path: String) async throws
    func rename(from: String, to: String) async throws
    /// Folders go with everything in them.
    func delete(_ path: String, isDir: Bool) async throws
    func setPermissions(_ path: String, mode: UInt32, recursive: Bool) async throws
}

/// Operations on the Mac's own file system, off the main thread.
struct LocalOperations: FileOperations {
    @concurrent
    func makeDirectory(_ path: String) async throws {
        try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: false)
    }

    @concurrent
    func rename(from: String, to: String) async throws {
        // moveItem replaces nothing: an existing target is an error
        try FileManager.default.moveItem(atPath: from, toPath: to)
    }

    /// Deleted for good after the confirmation, as on Linux (no Trash).
    @concurrent
    func delete(_ path: String, isDir: Bool) async throws {
        try FileManager.default.removeItem(atPath: path)
    }

    @concurrent
    func setPermissions(_ path: String, mode: UInt32, recursive: Bool) async throws {
        let fm = FileManager.default
        let attributes: [FileAttributeKey: Any] = [.posixPermissions: Int(mode)]
        // Collected first and changed from the inside out, so a folder
        // that loses its x bit is not entered afterwards
        var paths = [path]
        if recursive, let enumerator = fm.enumerator(atPath: path) {
            while let relative = enumerator.nextObject() as? String {
                paths.append((path as NSString).appendingPathComponent(relative))
            }
        }
        var failure: Error?
        for item in paths.reversed() {
            // Not through symbolic links, whose target may lie elsewhere
            if item != path, (try? fm.destinationOfSymbolicLink(atPath: item)) != nil { continue }
            do {
                try fm.setAttributes(attributes, ofItemAtPath: item)
            } catch {
                failure = failure ?? error
            }
        }
        if let failure { throw failure }
    }
}

/// Operations on the server of one connection.
struct RemoteOperations: FileOperations {
    let connection: FfiConnection

    func makeDirectory(_ path: String) async throws {
        try await connection.mkdir(path: path)
    }

    func rename(from: String, to: String) async throws {
        try await connection.rename(from: from, to: to)
    }

    func delete(_ path: String, isDir: Bool) async throws {
        if isDir {
            try await connection.deleteRecursive(path: path)
        } else {
            try await connection.delete(path: path)
        }
    }

    func setPermissions(_ path: String, mode: UInt32, recursive: Bool) async throws {
        if recursive {
            try await connection.chmodRecursive(path: path, mode: mode)
        } else {
            try await connection.chmod(path: path, mode: mode)
        }
    }
}
