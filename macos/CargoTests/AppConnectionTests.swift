// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// Connections closed by the model, in order.
@MainActor
private final class CloseRecorder {
    var closed: [FfiConnection] = []

    func record(_ connection: FfiConnection) {
        closed.append(connection)
    }

    func didClose(_ connection: FfiConnection) -> Bool {
        closed.contains { $0 === connection }
    }
}

/// Closing that never finishes until `release()` (a server that hangs).
private actor HangingClose {
    private var waiting: [CheckedContinuation<Void, Never>] = []

    func hang() async {
        await withCheckedContinuation { waiting.append($0) }
    }

    func release() {
        waiting.forEach { $0.resume() }
        waiting = []
    }
}

/// Switching sites or disconnecting keeps a running round alive (Linux
/// only detaches the queue) and never blocks the next connect.
@MainActor
final class AppConnectionTests: XCTestCase {
    private let sitesPath = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-connection-\(UUID().uuidString).json")
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-connection-\(UUID().uuidString)")

    override func setUpWithError() throws {
        setenv("CARGO_SITES_PATH", sitesPath.path, 1)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("a".utf8).write(to: directory.appendingPathComponent("a.txt"))
        try Data("b".utf8).write(to: directory.appendingPathComponent("b.txt"))
    }

    override func tearDownWithError() throws {
        unsetenv("CARGO_SITES_PATH")
        try? FileManager.default.removeItem(at: sitesPath)
        try? FileManager.default.removeItem(at: directory)
    }

    private func upload(_ name: String) -> FfiTransferRequest {
        FfiTransferRequest(
            filename: name,
            localPath: directory.appendingPathComponent(name).path,
            remotePath: "/srv/\(name)",
            direction: .upload
        )
    }

    /// Hands out `connections` in order, one per connect.
    private func connector(_ connections: [FfiConnection]) -> AppModel.Connector {
        var remaining = connections
        return { _, _ in remaining.removeFirst() }
    }

    func testSwitchingSitesKeepsTheOldRoundAlive() async throws {
        var rounds = 0
        let transfers = TransferQueueModel { _ in rounds += 1 }
        transfers.canAskConflicts = true
        let first = testMemoryConnection()
        let second = testMemoryConnection()
        let recorder = CloseRecorder()
        let model = AppModel(
            transfers: transfers,
            connector: connector([first, second]),
            closer: { connection in await recorder.record(connection) }
        )

        await model.connect(newSite(), secret: nil)
        XCTAssertTrue(model.connection === first)
        // a.txt exists afterwards, so the next round asks about it
        XCTAssertTrue(transfers.enqueue([upload("a.txt")], for: first))
        try await waitUntil { rounds == 1 }
        XCTAssertTrue(transfers.enqueue([upload("a.txt"), upload("b.txt")], for: first))
        try await waitUntil { transfers.conflicts.count == 1 }

        // Switch while the round waits for the answer
        await model.connect(newSite(), secret: nil)
        XCTAssertFalse(model.isConnecting, "a new connect is possible right away")
        XCTAssertTrue(model.connection === second)
        XCTAssertFalse(recorder.didClose(first), "the old round still needs its connection")

        transfers.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { rounds == 2 }
        let names = try await first.listDir(path: "/srv").map(\.name).sorted()
        XCTAssertEqual(names, ["a.txt", "b.txt"], "the rest of the old round completed")
        try await waitUntil { recorder.didClose(first) }
        XCTAssertFalse(recorder.didClose(second))
    }

    func testDisconnectKeepsTheRoundAlive() async throws {
        var rounds = 0
        let transfers = TransferQueueModel { _ in rounds += 1 }
        transfers.canAskConflicts = true
        let first = testMemoryConnection()
        let recorder = CloseRecorder()
        let model = AppModel(
            transfers: transfers,
            connector: connector([first]),
            closer: { connection in await recorder.record(connection) }
        )

        await model.connect(newSite(), secret: nil)
        XCTAssertTrue(transfers.enqueue([upload("a.txt")], for: first))
        try await waitUntil { rounds == 1 }
        XCTAssertTrue(transfers.enqueue([upload("a.txt"), upload("b.txt")], for: first))
        try await waitUntil { transfers.conflicts.count == 1 }

        await model.disconnect()
        XCTAssertNil(model.connection)
        XCTAssertFalse(recorder.didClose(first))

        transfers.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { rounds == 2 }
        let names = try await first.listDir(path: "/srv").map(\.name).sorted()
        XCTAssertEqual(names, ["a.txt", "b.txt"])
        try await waitUntil { recorder.didClose(first) }
    }

    func testHangingCloseDoesNotBlockConnecting() async throws {
        let first = testMemoryConnection()
        let second = testMemoryConnection()
        let third = testMemoryConnection()
        let hanging = HangingClose()
        let model = AppModel(
            connector: connector([first, second, third]),
            closer: { _ in await hanging.hang() }
        )
        await model.connect(newSite(), secret: nil)

        // The idle first connection is closed, but nothing waits for it
        var switched = false
        Task { await model.connect(newSite(), secret: nil); switched = true }
        try await waitUntil { switched }
        XCTAssertTrue(model.connection === second)
        XCTAssertFalse(model.isConnecting)

        var disconnected = false
        Task { await model.disconnect(); disconnected = true }
        try await waitUntil { disconnected }
        XCTAssertNil(model.connection)

        await model.connect(newSite(), secret: nil)
        XCTAssertTrue(model.connection === third, "later connects are not locked out")
        // Lets the tasks of a broken model finish, too
        await hanging.release()
    }
}
