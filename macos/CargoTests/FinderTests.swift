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

/// Drag and drop with the Finder and Quick Look of remote files.
@MainActor
final class FinderTests: XCTestCase {
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-finder-\(UUID().uuidString)")
    private var summaries: [FfiSummary] = []

    override func setUpWithError() throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        try? FileManager.default.removeItem(at: directory)
    }

    private func write(_ text: String, to relative: String) throws {
        let url = directory.appendingPathComponent(relative)
        try FileManager.default.createDirectory(
            at: url.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        try Data(text.utf8).write(to: url)
    }

    private func read(_ relative: String) throws -> String {
        try String(contentsOf: directory.appendingPathComponent(relative), encoding: .utf8)
    }

    /// A queue on a memory server with the local folder `up` uploaded to `/srv`.
    private func seededServer() async throws -> (TransferQueueModel, FfiConnection) {
        let transfers = TransferQueueModel { [weak self] summary in
            self?.summaries.append(summary)
        }
        let connection = testMemoryConnection()
        transfers.attach(connection)
        try write("one", to: "up/a.txt")
        try write("two", to: "up/b.txt")
        try write("deep", to: "up/x/sub/g.txt")
        try write("flat", to: "up/x/f.txt")
        let requests = await connection.expand(
            selection: [
                FfiSelection(name: "a.txt", isDir: false),
                FfiSelection(name: "b.txt", isDir: false),
                FfiSelection(name: "x", isDir: true),
            ],
            localDir: directory.appendingPathComponent("up").path,
            remoteDir: "/srv",
            direction: .upload
        )
        XCTAssertTrue(transfers.enqueue(requests, for: connection))
        try await waitUntil { self.summaries.count == 1 }
        return (transfers, connection)
    }

    func testUniqueDestinationAppendsNumber() throws {
        let file = directory.appendingPathComponent("a.txt")
        XCTAssertEqual(uniqueDestination(for: file), file, "free name stays")

        try write("a", to: "a.txt")
        XCTAssertEqual(uniqueDestination(for: file).lastPathComponent, "a 2.txt")

        try write("a", to: "a 2.txt")
        XCTAssertEqual(uniqueDestination(for: file).lastPathComponent, "a 3.txt")

        let folder = directory.appendingPathComponent("x")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        XCTAssertEqual(uniqueDestination(for: folder).lastPathComponent, "x 2")

        let dotted = directory.appendingPathComponent("v1.2")
        try FileManager.default.createDirectory(at: dotted, withIntermediateDirectories: true)
        XCTAssertEqual(uniqueDestination(for: dotted).lastPathComponent, "v1.2 2", "folders keep their dots")
    }

    func testFinderDropGroupsByParent() throws {
        try write("1", to: "one/a.txt")
        try write("2", to: "one/b.txt")
        try write("3", to: "two/c/inner.txt")
        let browser = BrowserModel(local: FileListModel(side: .local, source: FakeSource(entries: []), path: "/"))
        browser.attach(
            FileListModel(side: .remote, source: FakeSource(entries: []), path: "/srv"),
            connection: testMemoryConnection()
        )
        // Fake expansion: one call per transfer selection
        var expanded: [TransferSelection] = []
        browser.onTransfer = { expanded.append($0) }

        let urls = [
            directory.appendingPathComponent("one/a.txt"),
            directory.appendingPathComponent("two/c"),
            directory.appendingPathComponent("one/b.txt"),
        ]
        XCTAssertTrue(browser.remote?.onFileDrop?(urls) ?? false)

        XCTAssertEqual(expanded, [
            TransferSelection(
                direction: .upload,
                localDir: directory.appendingPathComponent("one").path,
                remoteDir: "/srv",
                selection: [FfiSelection(name: "a.txt", isDir: false), FfiSelection(name: "b.txt", isDir: false)]
            ),
            TransferSelection(
                direction: .upload,
                localDir: directory.appendingPathComponent("two").path,
                remoteDir: "/srv",
                selection: [FfiSelection(name: "c", isDir: true)]
            ),
        ])
    }

    func testPromiseCompletesWhenAllIdsFinished() async throws {
        let (transfers, connection) = try await seededServer()
        let local = directory.appendingPathComponent("down")
        try FileManager.default.createDirectory(at: local, withIntermediateDirectories: true)
        func download(_ name: String) -> FfiTransferRequest {
            FfiTransferRequest(
                filename: name,
                localPath: local.appendingPathComponent(name).path,
                remotePath: "/srv/\(name)",
                direction: .download
            )
        }

        let completed = await transfers.enqueueFrontAndWait([download("a.txt"), download("b.txt")], for: connection)
        XCTAssertEqual(completed, .completed)
        XCTAssertEqual(try read("down/a.txt"), "one")
        XCTAssertEqual(try read("down/b.txt"), "two")

        let failed = await transfers.enqueueFrontAndWait([download("a.txt"), download("missing.txt")], for: connection)
        guard case .failed(let message) = failed else {
            return XCTFail("expected a failure, got \(failed)")
        }
        XCTAssertFalse(message.isEmpty)

        let stale = await transfers.enqueueFrontAndWait([download("a.txt")], for: testMemoryConnection())
        XCTAssertEqual(stale, .notQueued)
    }

    func testPromiseWritesToUniqueDestinations() async throws {
        let (transfers, connection) = try await seededServer()
        let model = AppModel(transfers: transfers)
        model.connection = connection
        let finder = directory.appendingPathComponent("finder")
        try FileManager.default.createDirectory(at: finder, withIntermediateDirectories: true)
        let file = FfiSelection(name: "a.txt", isDir: false)
        let folder = FfiSelection(name: "x", isDir: true)

        try await model.writePromise(file, remoteDir: "/srv", to: finder.appendingPathComponent("a.txt"), on: connection)
        try await model.writePromise(file, remoteDir: "/srv", to: finder.appendingPathComponent("a.txt"), on: connection)
        try await model.writePromise(folder, remoteDir: "/srv", to: finder.appendingPathComponent("x"), on: connection)
        try await model.writePromise(folder, remoteDir: "/srv", to: finder.appendingPathComponent("x"), on: connection)

        XCTAssertEqual(try read("finder/a.txt"), "one")
        XCTAssertEqual(try read("finder/a 2.txt"), "one")
        XCTAssertEqual(try read("finder/x/f.txt"), "flat")
        XCTAssertEqual(try read("finder/x/sub/g.txt"), "deep")
        XCTAssertEqual(try read("finder/x 2/f.txt"), "flat")
        XCTAssertEqual(try read("finder/x 2/sub/g.txt"), "deep")

        // A connection that is no longer the current one writes nothing
        model.connection = testMemoryConnection()
        do {
            try await model.writePromise(file, remoteDir: "/srv", to: finder.appendingPathComponent("b.txt"), on: connection)
            XCTFail("expected an error")
        } catch {}
        XCTAssertFalse(FileManager.default.fileExists(atPath: finder.appendingPathComponent("b.txt").path))
    }

    func testPromiseDelegateHandsOverTheResult() async throws {
        let target = directory.appendingPathComponent("p.txt")
        let provider = RemoteEntryPromise(
            entry: entry("p.txt"),
            drag: EntryDrag(side: .remote, path: "/srv", names: ["p.txt"], isDir: [false]),
            write: { url in throw TransferFailure(message: "boom \(url.lastPathComponent)") }
        )
        XCTAssertEqual(provider.fileType, "public.plain-text")
        XCTAssertTrue(provider.writableTypes(for: NSPasteboard(name: .init("cargo-test"))).contains(.cargoEntry))
        let delegate = FinderPromiseDelegate.shared
        XCTAssertEqual(delegate.filePromiseProvider(provider, fileNameForType: provider.fileType), "p.txt")

        let message: String? = await withCheckedContinuation { done in
            delegate.filePromiseProvider(provider, writePromiseTo: target) { error in
                done.resume(returning: error?.localizedDescription)
            }
        }
        XCTAssertEqual(message, "boom p.txt")
    }

    func testLocalDropRefusesToReplaceAcrossItsOwnTree() async throws {
        try write("inner", to: "src/box/box/keep.txt")
        try write("outer", to: "src/box/top.txt")
        let box = directory.appendingPathComponent("src/box")
        let innerBox = directory.appendingPathComponent("src/box/box")

        // Replacing src/box/box with src/box: the destination is inside the source
        do {
            try await LocalDrop.copy([box], into: box) { _ in .replace }
            XCTFail("replace into its own folder must be refused")
        } catch let refusal as LocalDrop.Refusal {
            XCTAssertEqual(refusal.errorDescription, String(localized: "'\("box")' cannot be copied into itself"))
        }
        // Replacing src/box with src/box/box: the source is inside the destination
        do {
            try await LocalDrop.copy([innerBox], into: directory.appendingPathComponent("src")) { _ in .replace }
            XCTFail("replacing a folder with its own content must be refused")
        } catch let refusal as LocalDrop.Refusal {
            XCTAssertEqual(
                refusal.errorDescription,
                String(localized: "'\("box")' cannot be replaced by an item inside it")
            )
        }
        // A new name inside the source's own tree is refused, too
        do {
            try await LocalDrop.copy([box], into: innerBox) { _ in .replace }
            XCTFail("copy into its own subtree must be refused")
        } catch is LocalDrop.Refusal {}

        XCTAssertEqual(try read("src/box/box/keep.txt"), "inner")
        XCTAssertEqual(try read("src/box/top.txt"), "outer")
        XCTAssertFalse(FileManager.default.fileExists(atPath: innerBox.appendingPathComponent("box").path))
    }

    func testLocalDropAsksForExistingNames() async throws {
        try write("new a", to: "src/a.txt")
        try write("new b", to: "src/b.txt")
        try write("new c", to: "src/c.txt")
        try write("old a", to: "dst/a.txt")
        try write("old b", to: "dst/b.txt")
        let sources = ["a.txt", "b.txt", "c.txt"].map { directory.appendingPathComponent("src/\($0)") }
        var asked: [String] = []
        var answers: [LocalDrop.Choice] = [.keepBoth, .replace]

        try await LocalDrop.copy(sources, into: directory.appendingPathComponent("dst")) { name in
            asked.append(name)
            return answers.removeFirst()
        }

        XCTAssertEqual(asked, ["a.txt", "b.txt"])
        XCTAssertEqual(try read("dst/a.txt"), "old a")
        XCTAssertEqual(try read("dst/a 2.txt"), "new a")
        XCTAssertEqual(try read("dst/b.txt"), "new b")
        XCTAssertEqual(try read("dst/c.txt"), "new c")

        // Cancel stops the drop; a file dropped on its own folder is left alone
        try write("newer", to: "src/d.txt")
        try await LocalDrop.copy(
            [directory.appendingPathComponent("dst/c.txt"), sources[0], directory.appendingPathComponent("src/d.txt")],
            into: directory.appendingPathComponent("dst")
        ) { _ in .cancel }
        XCTAssertEqual(try read("dst/c.txt"), "new c")
        XCTAssertFalse(FileManager.default.fileExists(atPath: directory.appendingPathComponent("dst/d.txt").path))
    }

    func testRemotePreviewDownloadsIntoCache() async throws {
        let (_, connection) = try await seededServer()
        let list = FileListModel(side: .remote, source: RemoteSource(connection: connection), path: "/srv")
        await list.reload()
        let files = list.entries.filter { $0.name == "a.txt" || $0.name == "x" }

        let urls = await list.previewURLs(for: files)

        XCTAssertEqual(urls.count, 1, "folders are not previewed remotely")
        let url = try XCTUnwrap(urls.first)
        XCTAssertEqual(url.lastPathComponent, "a.txt")
        XCTAssertTrue(url.path.hasPrefix(PreviewCache.directory.path))
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "one")
        let again = await list.previewURLs(for: files)
        XCTAssertEqual(again, urls, "a second look uses the downloaded copy")
        XCTAssertEqual(list.status, String(localized: "\(list.entries.count) items"))

        let localList = FileListModel(side: .local, source: LocalSource(), path: directory.path)
        let local = await localList.previewURLs(for: [entry("up", dir: true)])
        XCTAssertEqual(local.map(\.path), [directory.appendingPathComponent("up").path])
    }
}
