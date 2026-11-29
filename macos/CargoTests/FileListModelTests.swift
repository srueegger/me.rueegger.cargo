// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

@MainActor
final class FileListModelTests: XCTestCase {
    func testFoldersFirstThenByName() async {
        let source = FakeSource(entries: [
            entry("b.txt", size: 30), entry("Zeta", dir: true), entry("a.txt", size: 10),
            entry("alpha", dir: true), entry("C.txt", size: 20),
        ])
        let model = FileListModel(side: .local, source: source, path: "/x")
        await model.reload()

        XCTAssertEqual(model.sorted().map(\.name), ["alpha", "Zeta", "a.txt", "b.txt", "C.txt"])

        model.sort = [SortKey(column: .name, ascending: false)]
        XCTAssertEqual(model.sorted().map(\.name), ["Zeta", "alpha", "C.txt", "b.txt", "a.txt"])

        model.sort = [SortKey(column: .size, ascending: false)]
        XCTAssertEqual(model.sorted().map(\.name), ["alpha", "Zeta", "b.txt", "C.txt", "a.txt"])
    }

    func testHiddenFilesFiltered() async {
        let source = FakeSource(entries: [
            entry(".hidden"), entry("visible"), entry(".config", dir: true),
        ])
        let model = FileListModel(side: .remote, source: source, path: "/srv")

        await model.reload()
        XCTAssertEqual(model.entries.map(\.name), ["visible"])

        model.showHidden = true
        await model.reload()
        XCTAssertEqual(Set(model.entries.map(\.name)), [".hidden", "visible", ".config"])
    }

    func testStaleLoadIsIgnored() async {
        let source = FakeSource(
            [.success([entry("old")]), .success([entry("new")])],
            holdFirst: true
        )
        let model = FileListModel(side: .remote, source: source, path: "/srv")

        let slow = Task { await model.reload() }
        while await source.callCount < 1 { await Task.yield() }
        await model.reload()
        XCTAssertEqual(model.entries.map(\.name), ["new"])

        await source.releaseFirst()
        await slow.value
        XCTAssertEqual(model.entries.map(\.name), ["new"])
        XCTAssertEqual(model.status, String(localized: "\(1) items"))
    }

    func testRemoteErrorReportsConnectionError() async {
        let source = FakeSource([.failure(.Connection("broken pipe"))])
        let model = FileListModel(side: .remote, source: source, path: "/srv")
        var reported: [String] = []
        model.onConnectionError = { reported.append($0) }

        await model.reload()

        XCTAssertEqual(reported, ["broken pipe"])
        XCTAssertEqual(model.status, String(localized: "Error: \("broken pipe")"))
        XCTAssertTrue(model.entries.isEmpty)
    }

    func testLocalErrorKeepsConnection() async {
        let source = FakeSource([.failure(.Io("denied"))])
        let model = FileListModel(side: .local, source: source, path: "/root")
        var reported = false
        model.onConnectionError = { _ in reported = true }

        await model.reload()

        XCTAssertFalse(reported)
        XCTAssertEqual(model.status, String(localized: "Error: \("denied")"))
    }

    func testEnterAndUpNavigate() async {
        let source = FakeSource(entries: [])
        let model = FileListModel(side: .remote, source: source, path: "/srv")
        var events: [NavigationEvent] = []
        model.onNavigate = { events.append($0) }

        await model.enter("docs")
        XCTAssertEqual(model.path, "/srv/docs")
        await model.up()
        await model.up()
        XCTAssertEqual(model.path, "/")
        await model.up()
        XCTAssertEqual(model.path, "/")

        XCTAssertEqual(events, [.enter("docs"), .up, .up])
        let calls = await source.calls
        XCTAssertEqual(calls, ["/srv/docs", "/srv", "/"])
    }

    func testActivatingFileCallsHook() async {
        let model = FileListModel(side: .local, source: FakeSource(entries: []), path: "/x")
        var activated: [String] = []
        model.onActivateFile = { activated.append($0.name) }

        await model.activate(entry("a.txt"))
        await model.activate(entry("sub", dir: true))

        XCTAssertEqual(activated, ["a.txt"])
        XCTAssertEqual(model.path, "/x/sub")
    }

    func testSortingTenThousandEntriesIsFast() {
        let model = FileListModel(side: .local, source: FakeSource(entries: []), path: "/x")
        var generator = SystemRandomNumberGenerator()
        model.entries = (0..<10_000).map { index in
            entry(
                "File \(UInt32.random(in: 0...UInt32.max, using: &generator)) \(index).txt",
                dir: index % 10 == 0,
                size: UInt64(index),
                modified: Int64(index)
            )
        }
        model.sort = [SortKey(column: .name, ascending: true)]

        var durations: [Duration] = []
        measure {
            let clock = ContinuousClock()
            let start = clock.now
            let rows = model.sorted()
            durations.append(clock.now - start)
            XCTAssertEqual(rows.count, 10_000)
        }

        // 50 ms on a developer Mac; shared CI runners are slower and set
        // CARGO_SORT_BUDGET_MS (via TEST_RUNNER_) to a looser bound
        let budget = ProcessInfo.processInfo.environment["CARGO_SORT_BUDGET_MS"]
            .flatMap(Int.init) ?? 50
        let median = durations.sorted()[durations.count / 2]
        XCTAssertLessThan(median, .milliseconds(budget), "median sort time \(median)")
    }
}
