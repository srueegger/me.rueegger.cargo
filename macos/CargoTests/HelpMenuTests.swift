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

/// The Help menu holds only Keyboard Shortcuts: no "Send Cargo Feedback
/// to Apple", which AppKit adds unless told otherwise.
@MainActor
final class HelpMenuTests: XCTestCase {
    func testFeedbackItemIsTurnedOff() {
        XCTAssertEqual(UserDefaults.standard.object(forKey: "NSShowFeedbackMenu") as? Bool, false)
    }

    func testHelpMenuHasOnlyShortcuts() async throws {
        try await waitUntil { NSApp.helpMenu != nil }
        let titles = NSApp.helpMenu?.items.filter { !$0.isSeparatorItem && !$0.isHidden }.map(\.title)
        XCTAssertEqual(titles, [String(localized: "Keyboard Shortcuts")])
    }
}
