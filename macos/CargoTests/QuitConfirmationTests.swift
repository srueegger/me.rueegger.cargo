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

/// Quitting with running transfers waits for the user's answer.
@MainActor
final class QuitConfirmationTests: XCTestCase {
    func testNoTransfersQuitsAtOnce() {
        var asked = 0
        let quit = QuitConfirmation(ask: { _ in asked += 1 }, reply: { _ in XCTFail("no reply expected") })

        XCTAssertEqual(quit.shouldTerminate(needsConfirmation: false), .terminateNow)
        XCTAssertEqual(asked, 0)
    }

    func testRunningTransfersWaitForTheAnswer() {
        var answers: [(Bool) -> Void] = []
        var replies: [Bool] = []
        let quit = QuitConfirmation(ask: { answers.append($0) }, reply: { replies.append($0) })

        XCTAssertEqual(quit.shouldTerminate(needsConfirmation: true), .terminateLater)
        XCTAssertEqual(answers.count, 1)
        XCTAssertEqual(replies, [], "nothing is decided before the user answers")

        // Another quit request while the question is open does not ask twice
        XCTAssertEqual(quit.shouldTerminate(needsConfirmation: true), .terminateLater)
        XCTAssertEqual(answers.count, 1)

        answers[0](false)
        XCTAssertEqual(replies, [false], "Cancel keeps Cargo running")

        XCTAssertEqual(quit.shouldTerminate(needsConfirmation: true), .terminateLater)
        XCTAssertEqual(answers.count, 2)
        answers[1](true)
        XCTAssertEqual(replies, [false, true])
    }

    func testAlertDefaultsToCancel() {
        let alert = QuitConfirmation.makeAlert()

        XCTAssertEqual(alert.messageText, String(localized: "Quit Cargo while transfers are running?"))
        XCTAssertEqual(alert.buttons.map(\.title), [String(localized: "Cancel"), String(localized: "Quit")])
        XCTAssertEqual(alert.buttons[0].keyEquivalent, "\r", "Return cancels")
        XCTAssertNotEqual(alert.buttons[1].keyEquivalent, "\r")
    }
}
