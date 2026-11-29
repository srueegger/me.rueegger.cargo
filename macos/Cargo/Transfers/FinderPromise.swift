// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import UniformTypeIdentifiers

/// `url`, or the first free name after it: "File.txt" → "File 2.txt",
/// "File 3.txt" …; folders keep their dots ("v1.2" → "v1.2 2").
func uniqueDestination(for url: URL) -> URL {
    let fileManager = FileManager.default
    var isDir: ObjCBool = false
    guard fileManager.fileExists(atPath: url.path, isDirectory: &isDir) else { return url }
    let parent = url.deletingLastPathComponent()
    let name = url.lastPathComponent
    let ext = isDir.boolValue ? "" : (name as NSString).pathExtension
    let stem = ext.isEmpty ? name : (name as NSString).deletingPathExtension
    var number = 2
    while true {
        let candidate = parent.appendingPathComponent(ext.isEmpty ? "\(stem) \(number)" : "\(stem) \(number).\(ext)")
        if !fileManager.fileExists(atPath: candidate.path) {
            return candidate
        }
        number += 1
    }
}

/// A transfer that did not work out, with the message to show.
struct TransferFailure: LocalizedError {
    let message: String

    var errorDescription: String? { message }
}

/// Writes a promised remote entry to the URL the Finder picked.
typealias PromiseWrite = @MainActor @Sendable (URL) async throws -> Void

/// What one remote row promises the Finder.
private final class PromisedEntry: Sendable {
    let name: String
    let drag: Data?
    let write: PromiseWrite

    init(name: String, drag: Data?, write: @escaping PromiseWrite) {
        self.name = name
        self.drag = drag
        self.write = write
    }
}

/// A remote row being dragged: a file promise for the Finder, written only
/// on drop, and the entry JSON for the other list.
final class RemoteEntryPromise: NSFilePromiseProvider {
    @MainActor
    convenience init(entry: FfiEntry, drag: EntryDrag, write: @escaping PromiseWrite) {
        let type: UTType = entry.isDir
            ? .folder
            : UTType(filenameExtension: (entry.name as NSString).pathExtension) ?? .data
        self.init(fileType: type.identifier, delegate: FinderPromiseDelegate.shared)
        userInfo = PromisedEntry(name: entry.name, drag: try? JSONEncoder().encode(drag), write: write)
    }

    override func writableTypes(for pasteboard: NSPasteboard) -> [NSPasteboard.PasteboardType] {
        super.writableTypes(for: pasteboard) + [.cargoEntry]
    }

    override func pasteboardPropertyList(forType type: NSPasteboard.PasteboardType) -> Any? {
        if type == .cargoEntry {
            return (userInfo as? PromisedEntry)?.drag
        }
        return super.pasteboardPropertyList(forType: type)
    }
}

/// Fulfils the promises of all remote rows. One shared instance: the
/// provider holds its delegate weakly, and a drop may outlive the list.
@MainActor
final class FinderPromiseDelegate: NSObject, NSFilePromiseProviderDelegate {
    static let shared = FinderPromiseDelegate()

    private let queue: OperationQueue = {
        let queue = OperationQueue()
        queue.name = "Cargo file promises"
        queue.qualityOfService = .userInitiated
        return queue
    }()

    func filePromiseProvider(_ filePromiseProvider: NSFilePromiseProvider, fileNameForType fileType: String) -> String {
        (filePromiseProvider.userInfo as? PromisedEntry)?.name ?? ""
    }

    func operationQueue(for filePromiseProvider: NSFilePromiseProvider) -> OperationQueue {
        queue
    }

    /// Called on `queue`. The download runs in the transfer queue; the
    /// handler is called once it finished, without blocking a thread.
    nonisolated func filePromiseProvider(
        _ filePromiseProvider: NSFilePromiseProvider,
        writePromiseTo url: URL,
        completionHandler: @escaping (Error?) -> Void
    ) {
        // AppKit's handler may be called from any thread
        nonisolated(unsafe) let completion = completionHandler
        guard let promised = filePromiseProvider.userInfo as? PromisedEntry else {
            completion(CocoaError(.fileWriteUnknown))
            return
        }
        Task { @MainActor in
            do {
                try await promised.write(url)
                completion(nil)
            } catch {
                completion(error)
            }
        }
    }
}
