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

    /// Row `name`, if it is in the list.
    private func row(_ model: TransferQueueModel, _ name: String) -> TransferRow? {
        model.items.first { $0.filename == name }
    }

    func testPausedRowShowsResume() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        let connection = testMemoryConnection()
        model.attach(connection)
        try await seed(model, connection)

        // The conflict question holds a.txt, so b.txt waits
        XCTAssertTrue(model.enqueue([upload("a.txt"), upload("b.txt")], for: connection))
        try await waitUntil { model.conflicts.count == 1 && self.row(model, "b.txt") != nil }
        let waiting = try XCTUnwrap(row(model, "b.txt"))
        XCTAssertEqual(waiting.actions, [.pause, .cancel])
        XCTAssertEqual(model.headerAction, .pause)

        XCTAssertTrue(model.pause(waiting.id))
        try await waitUntil { waiting.status == .paused }
        XCTAssertEqual(waiting.actions, [.resume, .cancel])
        XCTAssertEqual(waiting.statusLabel, String(localized: "Paused"))

        // a.txt ends; the paused row keeps the round open (no drain)
        model.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { self.row(model, "a.txt")?.status == .completed }
        XCTAssertEqual(summaries.count, 1, "no drain while something is paused")
        XCTAssertEqual(model.headerAction, .resume)
        XCTAssertFalse(model.quitNeedsConfirmation, "paused transfers do not count as running")
        try await waitUntil { !model.isRunning }

        XCTAssertTrue(model.resume(waiting.id))
        try await waitUntil { self.summaries.count == 2 }
        XCTAssertTrue(model.items.isEmpty, "succeeded rows are cleared after the round")
        XCTAssertEqual(model.headerAction, .hidden)
        let names = try await remoteNames(connection)
        XCTAssertEqual(names, ["a.txt", "b.txt"])
    }

    func testDetachDiscardsInactive() async throws {
        let model = makeModel()
        model.canAskConflicts = true
        var released: [FfiConnection] = []
        model.onRelease = { released.append($0) }
        let connection = testMemoryConnection()
        model.attach(connection)
        try await seed(model, connection)

        XCTAssertTrue(model.enqueue([upload("a.txt"), upload("b.txt")], for: connection))
        try await waitUntil { model.conflicts.count == 1 && self.row(model, "b.txt") != nil }
        let paused = try XCTUnwrap(row(model, "b.txt"))
        XCTAssertTrue(model.pause(paused.id))
        try await waitUntil { paused.status == .paused }

        model.detach()
        XCTAssertNil(row(model, "b.txt"), "the paused row goes on detach")
        let running = try XCTUnwrap(row(model, "a.txt"))
        XCTAssertTrue(running.detached)
        XCTAssertEqual(running.actions, [.cancel], "a row of a closed connection cannot be paused")
        XCTAssertEqual(model.headerAction, .hidden, "the header acts on the current connection only")
        XCTAssertTrue(released.isEmpty, "the running round keeps its connection")

        model.answerConflict(FfiConflictAnswer(action: .overwrite, applyToQueue: false))
        try await waitUntil { released.count == 1 }
        XCTAssertTrue(released.first === connection)
        XCTAssertTrue(model.items.isEmpty)
        XCTAssertFalse(model.isRunning)
        let names = try await remoteNames(connection)
        XCTAssertEqual(names, ["a.txt"], "the discarded row was never resumed")
    }

    func testDrainKeepsFailedRows() async throws {
        let model = makeModel()
        let connection = testMemoryConnection()
        model.attach(connection)

        XCTAssertTrue(model.enqueue([upload("missing.txt"), upload("a.txt")], for: connection))
        try await waitUntil { self.summaries.count == 1 }
        XCTAssertEqual(model.items.map(\.filename), ["missing.txt"], "only the succeeded row is cleared")
        let failed = try XCTUnwrap(model.items.first)
        XCTAssertEqual(failed.status, .failed)
        XCTAssertEqual(failed.actions, [.retry, .remove])
        XCTAssertFalse(model.isRunning)

        // Retry after the cause is gone
        try Data("now".utf8).write(to: directory.appendingPathComponent("missing.txt"))
        XCTAssertTrue(model.retry(failed.id))
        try await waitUntil { self.summaries.count == 2 }
        XCTAssertTrue(model.items.isEmpty)

        // Remove takes a failed row off the list (another name: missing.txt
        // is on the server now and would conflict)
        XCTAssertTrue(model.enqueue([upload("gone.txt")], for: connection))
        try await waitUntil { self.summaries.count == 3 }
        let again = try XCTUnwrap(model.items.first)
        XCTAssertTrue(model.remove(again.id))
        XCTAssertTrue(model.items.isEmpty)
    }

    func testRemainingTimeFormatting() {
        let en = Locale(identifier: "en")
        XCTAssertEqual(TransferRow.formatRemaining(45, locale: en), String(localized: "\("45s") left"))
        XCTAssertEqual(TransferRow.formatRemaining(185, locale: en), String(localized: "\("3m 5s") left"))
        XCTAssertEqual(TransferRow.formatRemaining(3725, locale: en), String(localized: "\("1h 2m") left"), "at most two units")
        XCTAssertEqual(TransferRow.formatRemaining(93784, locale: en), String(localized: "\("1d 2h") left"))

        let row = TransferRow(id: 1, filename: "a", direction: .upload)
        row.status = .active
        row.bytes = 1_000_000
        row.total = 3_000_000
        row.progress = 1.0 / 3
        XCTAssertEqual(row.statusLabel, "33% (\(formatSize(bytes: 1_000_000)) / \(formatSize(bytes: 3_000_000)))", "no speed yet")
        row.bytesPerSecond = 500_000
        let speed = ByteCountFormatter.string(fromByteCount: 500_000, countStyle: .file)
        XCTAssertEqual(row.statusLabel, "\(speed)/s · \(TransferRow.formatRemaining(4))")
        row.total = 0
        XCTAssertEqual(row.statusLabel, "\(speed)/s", "no remaining time without a total")
        row.status = .paused
        XCTAssertEqual(row.statusLabel, String(localized: "Paused"))
        row.status = .cancelled
        XCTAssertEqual(row.statusLabel, String(localized: "Cancelled"))
        row.error = "gone"
        XCTAssertEqual(row.statusLabel, String(localized: "Cancelled: \("gone")"))
    }

    func testOverwrittenFileNoteGetsItsText() {
        let model = makeModel()
        let request = FfiTransferRequest(filename: "a.txt", localPath: "/tmp/a.txt", remotePath: "/srv/a.txt", direction: .download)
        model.handle(.added(id: 7, request: request), from: 1)
        model.handle(.status(id: 7, status: .cancelled, error: overwrittenFileRemovedNote()), from: 1)
        let note = String(localized: "The existing file was overwritten and has been removed.")
        let row = try? XCTUnwrap(model.items.first { $0.id == 7 })
        XCTAssertEqual(row?.error, note)
        XCTAssertEqual(row?.statusLabel, String(localized: "Cancelled: \(note)"))
        XCTAssertEqual(TransferRow.errorText("550 Denied"), "550 Denied", "the core's own messages pass on")
        XCTAssertNil(TransferRow.errorText(nil))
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
