// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// A listing error only disconnects the connection it came from.
@MainActor
final class ConnectionErrorTests: XCTestCase {
    private let sitesPath = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-error-\(UUID().uuidString).json")

    override func setUpWithError() throws {
        setenv("CARGO_SITES_PATH", sitesPath.path, 1)
    }

    override func tearDownWithError() throws {
        unsetenv("CARGO_SITES_PATH")
        try? FileManager.default.removeItem(at: sitesPath)
    }

    func testErrorFromOldConnectionIsIgnored() async {
        let model = AppModel()
        let old = testMemoryConnection()
        let current = testMemoryConnection()
        model.connection = current

        await model.handleConnectionError("broken pipe", from: old)

        XCTAssertTrue(model.connection === current)
        XCTAssertNil(model.errorMessage)
    }

    func testErrorFromCurrentConnectionDisconnects() async {
        let model = AppModel()
        let current = testMemoryConnection()
        model.connection = current
        model.connectedSiteID = "site"

        await model.handleConnectionError("broken pipe", from: current)

        XCTAssertNil(model.connection)
        XCTAssertNil(model.connectedSiteID)
        XCTAssertEqual(model.errorMessage, String(localized: "Error: \("broken pipe")"))
    }

    func testBrowserReportsTheListsConnection() async {
        let browser = BrowserModel(local: FileListModel(side: .local, source: FakeSource(entries: []), path: "/"))
        let connection = testMemoryConnection()
        var reported: [(String, FfiConnection)] = []
        browser.onConnectionError = { reported.append(($0, $1)) }
        let remote = FileListModel(
            side: .remote,
            source: FakeSource([.failure(.Connection("gone"))]),
            path: "/srv"
        )
        browser.attach(remote, connection: connection)

        await remote.reload()

        XCTAssertEqual(reported.count, 1)
        XCTAssertEqual(reported.first?.0, "gone")
        XCTAssertTrue(reported.first?.1 === connection)
    }
}
