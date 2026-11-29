// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// The queue model against the core's in-memory server (`/srv`).
@MainActor
final class TransferQueueModelTests: XCTestCase {
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-queue-\(UUID().uuidString)")
    private var summaries: [FfiSummary] = []
    private var reloads: [FfiDirection] = []

    override func setUpWithError() throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("new".utf8).write(to: directory.appendingPathComponent("a.txt"))
        try Data("bee".utf8).write(to: directory.appendingPathComponent("b.txt"))
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private func makeModel() -> TransferQueueModel {
        let model = TransferQueueModel { [weak self] summary in
            self?.summaries.append(summary)
        }
        model.onReload = { [weak self] direction in
            self?.reloads.append(direction)
        }
        return model
    }

    private func upload(_ name: String) -> FfiTransferRequest {
        FfiTransferRequest(
            filename: name,
            localPath: directory.appendingPathComponent(name).path,
            remotePath: "/srv/\(name)",
            direction: .upload
        )
    }

    private func remoteNames(_ connection: FfiConnection) async throws -> [String] {
        try await connection.listDir(path: "/srv").map(\.name).sorted()
    }

    /// Upload `a.txt` once so the next upload of it conflicts.
    private func seed(_ model: TransferQueueModel, _ connection: FfiConnection) async throws {
        let before = summaries.count
        XCTAssertTrue(model.enqueue([upload("a.txt")], for: connection))
        try await waitUntil { self.summaries.count == before + 1 }
    }

    func testUploadCompletesAndClears() async throws {
        let model = makeModel()
        let connection = testMemoryConnection()
        model.attach(connection)

        XCTAssertTrue(model.enqueue([upload("a.txt")], for: connection))
        try await waitUntil { self.summaries.count == 1 }

        XCTAssertEqual(summaries[0].uploadsCompleted, 1)
        XCTAssertEqual(TransferNotifier.body(for: summaries[0]), String(localized: "'\("a.txt")' successfully uploaded"))
        XCTAssertEqual(reloads, [.upload])
        XCTAssertTrue(model.items.isEmpty, "finished rows are cleared after the round")
        XCTAssertFalse(model.isRunning)
        let names = try await remoteNames(connection)
        XCTAssertEqual(names, ["a.txt"])
    }

    func testConflictSheetAnswerIsUsed() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        let connection = testMemoryConnection()
        model.attach(connection)
        try await seed(model, connection)

        XCTAssertTrue(model.enqueue([upload("a.txt")], for: connection))
        try await waitUntil { model.conflicts.first?.filename == "a.txt" }
        model.answerConflict(FfiConflictAnswer(action: .rename, applyToQueue: false))
        try await waitUntil { self.summaries.count == 2 }

        XCTAssertTrue(model.conflicts.isEmpty)
        XCTAssertEqual(summaries[1].uploadsCompleted, 1)
        let names = try await remoteNames(connection)
        XCTAssertEqual(names.count, 2, "rename keeps the existing file: \(names)")
        XCTAssertTrue(names.contains("a.txt"))
    }

    func testStaleDrainAfterRestartKeepsTheConnection() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        var released: [FfiConnection] = []
        model.onRelease = { released.append($0) }
        let connection = testMemoryConnection()
        model.attach(connection) // the first queue gets tag 1
        try await seed(model, connection)

        // Round 2 on the same queue, held open by the conflict question
        XCTAssertTrue(model.enqueue([upload("a.txt"), upload("b.txt")], for: connection))
        try await waitUntil { model.conflicts.count == 1 }
        model.detach()
        XCTAssertTrue(released.isEmpty, "a running queue keeps its connection")

        // Round 1's drained event, still on its way to the main actor
        model.handle(.drained(FfiSummary(uploadsCompleted: 1, downloadsCompleted: 0, failed: 0, lastCompleted: nil)), from: 1)
        XCTAssertTrue(released.isEmpty, "a stale drain must not release a running round's connection")

        // Round 2's own drain releases it
        model.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { released.count == 1 }
        XCTAssertTrue(released.first === connection)
        let names = try await remoteNames(connection)
        XCTAssertEqual(names, ["a.txt", "b.txt"])
    }

    func testConflictWithoutWindowSkips() async throws {
        let model = makeModel()
        let connection = testMemoryConnection()
        model.attach(connection)
        try await seed(model, connection)

        XCTAssertTrue(model.enqueue([upload("a.txt")], for: connection))
        try await waitUntil { self.summaries.count == 2 }

        XCTAssertTrue(model.conflicts.isEmpty)
        XCTAssertEqual(summaries[1].uploadsCompleted, 0)
        XCTAssertEqual(summaries[1].failed, 0)
    }

    func testQuitNeedsConfirmationWhileRunning() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        let connection = testMemoryConnection()
        model.attach(connection)
        XCTAssertFalse(model.quitNeedsConfirmation)
        try await seed(model, connection)
        XCTAssertFalse(model.quitNeedsConfirmation)

        // The conflict question holds the round open
        XCTAssertTrue(model.enqueue([upload("a.txt")], for: connection))
        XCTAssertTrue(model.quitNeedsConfirmation, "running right after enqueue")
        try await waitUntil { !model.conflicts.isEmpty }
        XCTAssertTrue(model.quitNeedsConfirmation)
        XCTAssertTrue(model.isRunning)

        model.answerConflict(FfiConflictAnswer(action: .skip, applyToQueue: false))
        try await waitUntil { self.summaries.count == 2 }
        XCTAssertFalse(model.quitNeedsConfirmation)
        XCTAssertFalse(model.isRunning)
    }

    func testSecondConnectionDoesNotMixRows() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        let first = testMemoryConnection()
        model.attach(first)
        try await seed(model, first)

        // The first queue waits on a conflict while the user switches sites
        XCTAssertTrue(model.enqueue([upload("a.txt")], for: first))
        try await waitUntil { !model.conflicts.isEmpty }
        let held = try XCTUnwrap(model.items.first)

        let second = testMemoryConnection()
        model.detach()
        model.attach(second)
        XCTAssertFalse(model.enqueue([upload("b.txt")], for: first), "old connection no longer queues")
        XCTAssertTrue(model.enqueue([upload("b.txt")], for: second))
        try await waitUntil { self.summaries.count == 2 }

        XCTAssertEqual(model.items.map(\.id), [held.id], "only the held row of the first queue is left")
        XCTAssertEqual(model.items.first?.filename, "a.txt")
        XCTAssertEqual(model.items.first?.status, .active)
        XCTAssertTrue(model.isRunning, "the first queue is still working")
        let secondNames = try await remoteNames(second)
        XCTAssertEqual(secondNames, ["b.txt"])

        model.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { self.summaries.count == 3 }
        XCTAssertTrue(model.items.isEmpty)
        XCTAssertFalse(model.isRunning)
        let firstNames = try await remoteNames(first)
        XCTAssertEqual(firstNames, ["a.txt"])
    }

    func testStatusLabelMatchesLinux() {
        let row = TransferRow(id: 1, filename: "a", direction: .upload)
        XCTAssertEqual(row.statusLabel, String(localized: "Queued"))
        row.status = .active
        row.bytes = 512
        row.total = 2048
        row.progress = 0.25
        XCTAssertEqual(row.statusLabel, "25% (\(formatSize(bytes: 512)) / \(formatSize(bytes: 2048)))")
        row.total = 0
        XCTAssertEqual(row.statusLabel, "25% (\(formatSize(bytes: 512)))")
        row.status = .failed
        XCTAssertEqual(row.statusLabel, String(localized: "Failed"))
        row.error = "boom"
        XCTAssertEqual(row.statusLabel, String(localized: "Failed: \("boom")"))
        row.status = .skipped
        XCTAssertEqual(row.statusLabel, String(localized: "Skipped"))
    }

    func testCompletionTextsMatchLinux() {
        func summary(_ up: UInt32, _ down: UInt32, _ failed: UInt32, last: FfiDirection = .upload) -> FfiSummary {
            FfiSummary(
                uploadsCompleted: up, downloadsCompleted: down, failed: failed,
                lastCompleted: up + down > 0 ? FfiCompletedTransfer(filename: "f", direction: last) : nil
            )
        }
        XCTAssertNil(TransferNotifier.body(for: summary(0, 0, 0)))
        XCTAssertEqual(TransferNotifier.body(for: summary(0, 0, 2)), String(localized: "Transfer failed"))
        XCTAssertEqual(TransferNotifier.body(for: summary(0, 1, 0, last: .download)), String(localized: "'\("f")' successfully downloaded"))
        XCTAssertEqual(TransferNotifier.body(for: summary(2, 0, 1)), String(localized: "Transfer completed with \(1) errors"))
        XCTAssertEqual(TransferNotifier.body(for: summary(2, 0, 0)), String(localized: "All files successfully uploaded"))
        XCTAssertEqual(TransferNotifier.body(for: summary(0, 3, 0)), String(localized: "All files successfully downloaded"))
        XCTAssertEqual(TransferNotifier.body(for: summary(1, 1, 0)), String(localized: "All files successfully transferred"))
    }
}
