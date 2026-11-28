// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// Remote source whose previews are files in the preview cache; records
/// every download.
@MainActor
private final class PreviewSource: DirectorySource {
    private(set) var downloads: [String] = []
    private(set) var files: [URL] = []

    func list(_ path: String, showHidden: Bool) async throws -> [FfiEntry] {
        []
    }

    func previewURL(for path: String) async throws -> URL {
        downloads.append(path)
        let url = try PreviewCache.newLocation(named: (path as NSString).lastPathComponent)
        try Data("preview".utf8).write(to: url)
        files.append(url)
        return url
    }
}

/// Remote Quick Look: size limit, and no work for a replaced selection.
@MainActor
final class PreviewTests: XCTestCase {
    func testLargeRemoteFilesAreNotDownloaded() async throws {
        let source = PreviewSource()
        let list = FileListModel(side: .remote, source: source, path: "/srv")
        let big = entry("big.iso", size: FileListModel.previewSizeLimit + 1)
        let small = entry("small.txt", size: 10)

        let urls = await list.previewURLs(for: [big, small])

        XCTAssertEqual(source.downloads, ["/srv/small.txt"])
        XCTAssertEqual(urls.map(\.lastPathComponent), ["small.txt"])
        XCTAssertEqual(list.status, String(localized: "File too large for preview"))
    }

    func testFileAtTheLimitIsPreviewed() async throws {
        let source = PreviewSource()
        let list = FileListModel(side: .remote, source: source, path: "/srv")

        let urls = await list.previewURLs(for: [entry("edge.bin", size: FileListModel.previewSizeLimit)])

        XCTAssertEqual(urls.count, 1)
        XCTAssertEqual(source.downloads, ["/srv/edge.bin"])
    }

    func testReplacedGenerationStopsAndCleansUp() async throws {
        let source = PreviewSource()
        let list = FileListModel(side: .remote, source: source, path: "/srv")
        let files = [entry("a.txt", size: 1), entry("b.txt", size: 1)]

        // The selection changes while the first file downloads
        let urls = await list.previewURLs(for: files, isCurrent: { source.downloads.isEmpty })

        XCTAssertEqual(source.downloads, ["/srv/a.txt"], "no download for a replaced generation")
        XCTAssertTrue(urls.isEmpty)
        let stale = try XCTUnwrap(source.files.first)
        XCTAssertFalse(FileManager.default.fileExists(atPath: stale.path), "stale preview removed")
        XCTAssertFalse(
            FileManager.default.fileExists(atPath: stale.deletingLastPathComponent().path),
            "with its cache folder"
        )
        XCTAssertNotEqual(list.status, String(localized: "Loading…"))

        // Not cached: a later look downloads it again
        let again = await list.previewURLs(for: files)
        XCTAssertEqual(again.count, 2)
        XCTAssertEqual(source.downloads, ["/srv/a.txt", "/srv/a.txt", "/srv/b.txt"])
    }

    func testCancelledTaskDownloadsNothing() async throws {
        let source = PreviewSource()
        let list = FileListModel(side: .remote, source: source, path: "/srv")
        let task = Task { await list.previewURLs(for: [entry("a.txt", size: 1)]) }
        task.cancel()

        let urls = await task.value

        XCTAssertTrue(urls.isEmpty)
        XCTAssertTrue(source.downloads.isEmpty)
    }
}
