// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class BindingsTests: XCTestCase {
    func testFormatSizeFromRust() {
        XCTAssertEqual(formatSize(bytes: 1536), "1.5 KB")
        XCTAssertEqual(joinRemote(dir: "/a/", name: "b"), "/a/b")
    }
}
