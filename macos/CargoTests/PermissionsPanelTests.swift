// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// The numeric field follows `src/dialogs/chmod_dialog.rs`: up to four octal
/// digits (setuid, setgid, sticky), the typed value is the result, and an
/// invalid value changes nothing.
@MainActor
final class PermissionsPanelTests: XCTestCase {
    func testShowsSpecialBitsAsFourDigits() {
        let panel = PermissionsPanel(mode: 0o4755, showsRecursive: false)
        XCTAssertEqual(panel.octalValue, "4755")
        XCTAssertEqual(panel.mode, 0o4755)
    }

    func testShowsPlainModeAsThreeDigits() {
        let panel = PermissionsPanel(mode: 0o644, showsRecursive: false)
        XCTAssertEqual(panel.octalValue, "644")
        XCTAssertEqual(panel.mode, 0o644)
    }

    func testTypedFourDigitValueSetsSpecialBits() {
        let panel = PermissionsPanel(mode: 0o644, showsRecursive: false)
        panel.octalValue = "2750"
        XCTAssertEqual(panel.mode, 0o2750)
    }

    func testTypedThreeDigitValueClearsSpecialBits() {
        let panel = PermissionsPanel(mode: 0o4755, showsRecursive: false)
        panel.octalValue = "755"
        XCTAssertEqual(panel.mode, 0o755)
    }

    func testInvalidValueAppliesNothing() {
        let panel = PermissionsPanel(mode: 0o644, showsRecursive: false)
        panel.octalValue = "9"
        XCTAssertNil(panel.mode)
        panel.octalValue = "17777"
        XCTAssertNil(panel.mode)
    }
}
