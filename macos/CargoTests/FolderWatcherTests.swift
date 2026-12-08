// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// The session folder is watched, so editors that save by renaming a new
/// file over the old one are seen; a burst of events is reported once.
@MainActor
final class FolderWatcherTests: XCTestCase {
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-watch-\(UUID().uuidString)")
    nonisolated private var file: URL { directory.appendingPathComponent("index.php") }

    override func setUpWithError() throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("old".utf8).write(to: file)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    /// Polls `condition` for up to `seconds`.
    private func wait(seconds: Double, for condition: () -> Bool) async throws {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(20))
        }
    }

    func testWatcherSeesAtomicSave() async throws {
        var changes = 0
        let watcher = FolderWatcher(directory: directory, fileName: "index.php") { changes += 1 }
        defer { watcher.stop() }

        try Data("new".utf8).write(to: file, options: .atomic)
        try await wait(seconds: 3) { changes > 0 }
        XCTAssertEqual(changes, 1, "an atomic save is reported within 3 s")

        // Nothing more without another save
        try await Task.sleep(for: .milliseconds(1500))
        XCTAssertEqual(changes, 1)
    }

    func testWatcherSeesSaveInPlace() async throws {
        var changes = 0
        let watcher = FolderWatcher(directory: directory, fileName: "index.php") { changes += 1 }
        defer { watcher.stop() }

        let handle = try FileHandle(forWritingTo: file)
        try handle.seekToEnd()
        try handle.write(contentsOf: Data(" appended".utf8))
        try handle.close()
        try await wait(seconds: 3) { changes > 0 }
        XCTAssertEqual(changes, 1)
    }

    func testWatcherBundlesBurst() async throws {
        var changes = 0
        let start = Date()
        var reportedAfter: TimeInterval?
        let watcher = FolderWatcher(directory: directory, fileName: "index.php") {
            changes += 1
            reportedAfter = reportedAfter ?? Date().timeIntervalSince(start)
        }
        defer { watcher.stop() }

        // Several events per save, as some editors do: backup, temp file,
        // rename, write again
        for round in 0..<5 {
            try Data("round \(round)".utf8).write(to: file, options: round.isMultiple(of: 2) ? .atomic : [])
            try Data("tmp".utf8).write(to: directory.appendingPathComponent(".index.php.swp"))
            try await Task.sleep(for: .milliseconds(150))
        }
        try await wait(seconds: 3) { changes > 0 }
        try await Task.sleep(for: .milliseconds(1500))
        XCTAssertEqual(changes, 1, "one report for the whole burst")
        // Only after a second of quiet
        XCTAssertGreaterThanOrEqual(reportedAfter ?? 0, 0.6 + 1.0 - 0.1)
    }

    func testMissingFolderIsAFailure() {
        let gone = FolderWatcher(directory: directory.appendingPathComponent("gone"), fileName: "index.php") {}
        defer { gone.stop() }
        XCTAssertNotNil(gone.failure)
        let watched = FolderWatcher(directory: directory, fileName: "index.php") {}
        defer { watched.stop() }
        XCTAssertNil(watched.failure)
    }

    func testStoppedWatcherIsSilent() async throws {
        var changes = 0
        let watcher = FolderWatcher(directory: directory, fileName: "index.php") { changes += 1 }
        try Data("new".utf8).write(to: file, options: .atomic)
        try await Task.sleep(for: .milliseconds(100))
        watcher.stop()
        try await Task.sleep(for: .milliseconds(1500))
        XCTAssertEqual(changes, 0, "a pending report is dropped on stop")
    }
}
