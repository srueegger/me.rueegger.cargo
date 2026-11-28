// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import XCTest
@testable import Cargo

/// Synchronized navigation, as in `src/window/sync_nav.rs`.
@MainActor
final class BrowserModelTests: XCTestCase {
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-browser-\(UUID().uuidString)")

    override func setUpWithError() throws {
        try FileManager.default.createDirectory(
            at: directory.appendingPathComponent("docs"),
            withIntermediateDirectories: true
        )
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private func makeBrowser() -> (BrowserModel, FileListModel) {
        let local = FileListModel(side: .local, source: LocalSource(), path: directory.path)
        let browser = BrowserModel(local: local)
        let remote = FileListModel(side: .remote, source: FakeSource(entries: []), path: "/srv")
        browser.attach(remote, connection: testMemoryConnection())
        return (browser, remote)
    }

    func testLocalNavigationMovesRemote() async throws {
        let (browser, remote) = makeBrowser()
        browser.syncNavigation = true

        await browser.local.enter("docs")
        try await waitUntil { remote.path == "/srv/docs" }

        await browser.local.up()
        try await waitUntil { remote.path == "/srv" }
    }

    func testRemoteNavigationMovesLocal() async throws {
        let (browser, remote) = makeBrowser()
        browser.syncNavigation = true

        await remote.enter("docs")
        try await waitUntil { browser.local.path == self.directory.appendingPathComponent("docs").path }
    }

    func testRemoteFolderMissingLocallyKeepsLocalPath() async throws {
        let (browser, remote) = makeBrowser()
        browser.syncNavigation = true

        await remote.enter("nowhere")
        try await waitUntil {
            browser.local.status == String(localized: "Directory ‘\("nowhere")’ not found locally")
        }
        XCTAssertEqual(browser.local.path, directory.path)
    }

    func testNoSyncWhenOff() async throws {
        let (browser, remote) = makeBrowser()

        await browser.local.enter("docs")
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(remote.path, "/srv")
    }

    func testRemoteErrorReachesBrowser() async throws {
        let local = FileListModel(side: .local, source: LocalSource(), path: directory.path)
        let browser = BrowserModel(local: local)
        var reported: [String] = []
        browser.onConnectionError = { message, _ in reported.append(message) }
        let remote = FileListModel(
            side: .remote,
            source: FakeSource([.failure(.Connection("gone"))]),
            path: "/srv"
        )
        browser.attach(remote, connection: testMemoryConnection())

        await remote.reload()
        XCTAssertEqual(reported, ["gone"])

        browser.detach()
        XCTAssertNil(browser.remote)
    }
    func testDropFromOtherListTransfers() throws {
        let (browser, _) = makeBrowser()
        var started: [TransferSelection] = []
        browser.onTransfer = { started.append($0) }
        let drag = EntryDrag(side: .remote, path: "/srv/in", names: ["a.txt", "dir"], isDir: [false, true])

        XCTAssertFalse(browser.drop(drag, on: .remote), "no drop onto the source list")
        XCTAssertTrue(browser.drop(drag, on: .local))
        XCTAssertEqual(started, [TransferSelection(
            direction: .download,
            localDir: directory.path,
            remoteDir: "/srv/in",
            selection: [FfiSelection(name: "a.txt", isDir: false), FfiSelection(name: "dir", isDir: true)]
        )])
    }

    func testDragPayloadJoinsRows() throws {
        let pasteboard = NSPasteboard(name: NSPasteboard.Name("cargo-test-\(UUID().uuidString)"))
        defer { pasteboard.releaseGlobally() }
        pasteboard.clearContents()
        pasteboard.writeObjects([
            EntryDrag(side: .local, path: "/tmp", names: ["a"], isDir: [false]).pasteboardItem(),
            EntryDrag(side: .local, path: "/tmp", names: ["b"], isDir: [true]).pasteboardItem(),
        ])
        XCTAssertEqual(
            EntryDrag.read(from: pasteboard),
            EntryDrag(side: .local, path: "/tmp", names: ["a", "b"], isDir: [false, true])
        )
    }
}
