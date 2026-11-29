// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// Directory source with scripted answers: call `n` gets `responses[n]`
/// (the last one repeats). With `holdFirst`, the first call waits until
/// `releaseFirst()`.
actor FakeSource: DirectorySource {
    private let responses: [Result<[FfiEntry], FfiError>]
    private var held: CheckedContinuation<Void, Never>?
    private var holdFirst: Bool
    private(set) var calls: [String] = []

    init(_ responses: [Result<[FfiEntry], FfiError>], holdFirst: Bool = false) {
        self.responses = responses
        self.holdFirst = holdFirst
    }

    init(entries: [FfiEntry]) {
        self.init([.success(entries)])
    }

    func list(_ path: String, showHidden: Bool) async throws -> [FfiEntry] {
        let index = min(calls.count, responses.count - 1)
        calls.append(path)
        if holdFirst, index == 0 {
            holdFirst = false
            await withCheckedContinuation { held = $0 }
        }
        return try responses[index].get()
    }

    func releaseFirst() {
        held?.resume()
        held = nil
    }

    var callCount: Int { calls.count }
}

func entry(_ name: String, dir: Bool = false, size: UInt64 = 0, modified: Int64? = nil) -> FfiEntry {
    FfiEntry(name: name, isDir: dir, size: size, modified: modified, permissions: dir ? "755" : "644")
}

/// Polls `condition` on the main actor for up to two seconds.
@MainActor
func waitUntil(
    _ condition: () -> Bool,
    file: StaticString = #filePath,
    line: UInt = #line
) async throws {
    for _ in 0..<200 {
        if condition() { return }
        try await Task.sleep(for: .milliseconds(10))
    }
    XCTFail("condition not met in time", file: file, line: line)
}
