// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class KeychainTests: XCTestCase {
    private let service = "me.rueegger.cargo.tests"

    override func setUpWithError() throws {
        try XCTSkipIf(
            ProcessInfo.processInfo.environment["CARGO_SKIP_KEYCHAIN_TESTS"] == "1",
            "Keychain tests are disabled"
        )
    }

    func testMissingKeychainItemReturnsNil() {
        let id = UUID().uuidString
        XCTAssertNil(Keychain.password(for: id, service: service))
    }

    func testSetThenReadThenDelete() throws {
        let id = UUID().uuidString
        try Keychain.setPassword("first", for: id, service: service)
        XCTAssertEqual(Keychain.password(for: id, service: service), "first")

        // Setting again replaces the stored password
        try Keychain.setPassword("second", for: id, service: service)
        XCTAssertEqual(Keychain.password(for: id, service: service), "second")

        Keychain.deletePassword(for: id, service: service)
        XCTAssertNil(Keychain.password(for: id, service: service))
    }
}
