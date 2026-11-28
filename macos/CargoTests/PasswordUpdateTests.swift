// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// The site manager writes the keychain only for a real change against
/// what it loaded, so a failed read never deletes the stored password.
final class PasswordUpdateTests: XCTestCase {
    func testFailedReadNeverDeletes() {
        XCTAssertNil(PasswordUpdate.decide(wanted: nil, loaded: .failed(errSecInteractionNotAllowed)))
    }

    func testUnchangedPasswordWritesNothing() {
        XCTAssertNil(PasswordUpdate.decide(wanted: "pw", loaded: .found("pw")))
        XCTAssertNil(PasswordUpdate.decide(wanted: nil, loaded: .missing))
    }

    func testChangesAreWritten() {
        XCTAssertEqual(PasswordUpdate.decide(wanted: "new", loaded: .found("old")), .store("new"))
        XCTAssertEqual(PasswordUpdate.decide(wanted: "new", loaded: .missing), .store("new"))
        XCTAssertEqual(PasswordUpdate.decide(wanted: "new", loaded: .failed(errSecAuthFailed)), .store("new"))
        XCTAssertEqual(PasswordUpdate.decide(wanted: nil, loaded: .found("old")), .remove)
    }
}

final class SitePasswordStateTests: XCTestCase {
    func testFailedLoadThenWorkingKeychainKeepsPassword() {
        var state = SitePasswordState()
        // The keychain refused the first read (locked, access denied)
        let shown = state.load(.failed(errSecInteractionNotAllowed))
        XCTAssertEqual(shown, "")

        // Leaving the site with the empty form, even if the keychain would
        // answer by now
        let update = state.update(wanted: nil)

        XCTAssertNil(update, "the stored password must not be deleted")
    }

    func testEditedPasswordIsStoredOnce() {
        var state = SitePasswordState()
        XCTAssertEqual(state.load(.found("old")), "old")
        let update = state.update(wanted: "new")
        XCTAssertEqual(update, .store("new"))
        state.didWrite(.store("new"))
        XCTAssertNil(state.update(wanted: "new"))
    }
}
