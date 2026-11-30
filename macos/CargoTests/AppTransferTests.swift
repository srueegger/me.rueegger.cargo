// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// A transfer goes to the server it was started for.
@MainActor
final class AppTransferTests: XCTestCase {
    private let sitesPath = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-transfer-\(UUID().uuidString).json")
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-transfer-\(UUID().uuidString)")

    override func setUpWithError() throws {
        setenv("CARGO_SITES_PATH", sitesPath.path, 1)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("a".utf8).write(to: directory.appendingPathComponent("a.txt"))
    }

    override func tearDownWithError() throws {
        unsetenv("CARGO_SITES_PATH")
        try? FileManager.default.removeItem(at: sitesPath)
        try? FileManager.default.removeItem(at: directory)
    }

    func testSelectionForOldConnectionIsNotQueued() async throws {
        var rounds = 0
        let transfers = TransferQueueModel { _ in rounds += 1 }
        // Not closed when it is released: its server is checked below (the
        // in-memory server refuses a closed connection)
        let model = AppModel(transfers: transfers, closer: { _ in })
        let first = testMemoryConnection()
        let second = testMemoryConnection()
        model.connection = first
        transfers.attach(first)
        let selection = TransferSelection(
            direction: .upload,
            localDir: directory.path,
            remoteDir: "/srv",
            selection: [FfiSelection(name: "a.txt", isDir: false)]
        )

        // Started for the first connection, which is replaced before the
        // transfer task runs
        model.browser.onTransfer?(selection)
        model.connection = second
        transfers.attach(second)
        try await Task.sleep(for: .milliseconds(200))

        XCTAssertEqual(rounds, 0)
        let onSecond = try await second.listDir(path: "/srv")
        XCTAssertTrue(onSecond.isEmpty, "nothing reached the new server")
        let onFirst = try await first.listDir(path: "/srv")
        XCTAssertTrue(onFirst.isEmpty)

        // Started for the current connection, it goes through
        model.browser.onTransfer?(selection)
        try await waitUntil { rounds == 1 }
        let names = try await second.listDir(path: "/srv").map(\.name)
        XCTAssertEqual(names, ["a.txt"])
    }
}
