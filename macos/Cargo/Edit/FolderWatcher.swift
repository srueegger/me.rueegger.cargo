// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation

/// Watches an edit session's folder and the file in it, and reports "the
/// file may have changed" once nothing happened for `delay` (one second).
///
/// The folder sees editors that save by writing a new file and renaming it
/// over the old one (TextEdit, most others); the file itself sees editors
/// that write in place. The file is opened again after every folder event,
/// since a rename-save replaces it. Whether the content really changed is
/// the core's business (it compares checksums), so a burst of events or an
/// unrelated one (a lock file of the editor) costs at most a cheap check.
@MainActor
final class FolderWatcher {
    private let directory: URL
    private let fileName: String
    private let delay: Duration
    private let onChange: @MainActor () -> Void
    private let sources = Sources()
    /// The pending report; replaced by every event.
    private var pending: Task<Void, Never>?
    private var stopped = false
    /// Why the folder cannot be watched (then no save is ever reported);
    /// `nil` while it is watched.
    private(set) var failure: String?

    init(
        directory: URL,
        fileName: String,
        delay: Duration = .seconds(1),
        onChange: @escaping @MainActor () -> Void
    ) {
        self.directory = directory
        self.fileName = fileName
        self.delay = delay
        self.onChange = onChange
        sources.folder = makeSource(for: directory, mask: .write)
        if sources.folder == nil {
            failure = String(cString: strerror(errno))
        }
        watchFile()
    }

    /// Stop watching; a pending report is dropped.
    func stop() {
        stopped = true
        pending?.cancel()
        pending = nil
        sources.cancelAll()
    }

    /// (Re)open the file; it may be missing for a moment during a save.
    private func watchFile() {
        sources.file?.cancel()
        sources.file = makeSource(
            for: directory.appendingPathComponent(fileName),
            mask: [.write, .extend, .delete, .rename, .attrib]
        )
    }

    private func makeSource(for url: URL, mask: DispatchSource.FileSystemEvent) -> DispatchSourceFileSystemObject? {
        let descriptor = open(url.path, O_EVTONLY)
        guard descriptor >= 0 else { return nil }
        let source = DispatchSource.makeFileSystemObjectSource(fileDescriptor: descriptor, eventMask: mask, queue: .main)
        source.setEventHandler { [weak self] in
            MainActor.assumeIsolated { self?.changed() }
        }
        source.setCancelHandler {
            close(descriptor)
        }
        source.resume()
        return source
    }

    private func changed() {
        guard !stopped else { return }
        // A rename-save put a new file there; an in-place one keeps it
        watchFile()
        pending?.cancel()
        let delay = delay
        pending = Task { [weak self] in
            try? await Task.sleep(for: delay)
            guard !Task.isCancelled, let self, !self.stopped else { return }
            self.pending = nil
            self.onChange()
        }
    }
}

/// The dispatch sources, cancelled when the watcher goes away without
/// `stop()` (a main-actor class cannot touch its state in `deinit`).
private final class Sources: @unchecked Sendable {
    var folder: DispatchSourceFileSystemObject?
    var file: DispatchSourceFileSystemObject?

    func cancelAll() {
        folder?.cancel()
        file?.cancel()
        folder = nil
        file = nil
    }

    deinit {
        folder?.cancel()
        file?.cancel()
    }
}
