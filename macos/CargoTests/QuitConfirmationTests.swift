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

/// Quitting with running transfers or unsent edits waits for the user's answer.
@MainActor
final class QuitConfirmationTests: XCTestCase {
    func testNoTransfersQuitsAtOnce() {
        var asked = 0
        let quit = QuitConfirmation(ask: { _, _ in asked += 1 }, reply: { _ in XCTFail("no reply expected") })

        XCTAssertEqual(quit.shouldTerminate(transfersRunning: false, unsentFiles: []), .terminateNow)
        XCTAssertEqual(asked, 0)
    }

    func testRunningTransfersWaitForTheAnswer() {
        var answers: [(Bool) -> Void] = []
        var replies: [Bool] = []
        let quit = QuitConfirmation(ask: { answers.append($1) }, reply: { replies.append($0) })

        XCTAssertEqual(quit.shouldTerminate(transfersRunning: true, unsentFiles: []), .terminateLater)
        XCTAssertEqual(answers.count, 1)
        XCTAssertEqual(replies, [], "nothing is decided before the user answers")

        // Another quit request while the question is open does not ask twice
        XCTAssertEqual(quit.shouldTerminate(transfersRunning: true, unsentFiles: []), .terminateLater)
        XCTAssertEqual(answers.count, 1)

        answers[0](false)
        XCTAssertEqual(replies, [false], "Cancel keeps Cargo running")

        XCTAssertEqual(quit.shouldTerminate(transfersRunning: true, unsentFiles: []), .terminateLater)
        XCTAssertEqual(answers.count, 2)
        answers[1](true)
        XCTAssertEqual(replies, [false, true])
    }

    func testUnsentEditsAsk() {
        var questions: [QuitQuestion] = []
        let quit = QuitConfirmation(ask: { question, _ in questions.append(question) }, reply: { _ in })

        XCTAssertEqual(quit.shouldTerminate(transfersRunning: false, unsentFiles: ["index.php"]), .terminateLater)
        XCTAssertEqual(questions, [QuitQuestion(transfersRunning: false, unsentFiles: ["index.php"])])
    }

    func testAlertDefaultsToCancel() {
        let alert = QuitConfirmation.makeAlert(QuitQuestion(transfersRunning: true, unsentFiles: []))

        XCTAssertEqual(alert.messageText, String(localized: "Quit Cargo while transfers are running?"))
        XCTAssertEqual(alert.informativeText, String(localized: "The running transfers will be cancelled."))
        XCTAssertEqual(alert.buttons.map(\.title), [String(localized: "Cancel"), String(localized: "Quit")])
        XCTAssertEqual(alert.buttons[0].keyEquivalent, "\r", "Return cancels")
        XCTAssertNotEqual(alert.buttons[1].keyEquivalent, "\r")
    }

    func testQuitAlertNamesUnsentFiles() {
        let alert = QuitConfirmation.makeAlert(QuitQuestion(transfersRunning: false, unsentFiles: ["index.php", "style.css"]))

        XCTAssertEqual(alert.messageText, String(localized: "Changes Not Uploaded"))
        let files = "index.php, style.css"
        XCTAssertEqual(
            alert.informativeText,
            String(localized: "Changes to these files were not uploaded and will be lost: \(files)")
        )
        XCTAssertTrue(alert.informativeText.contains("index.php"))
        XCTAssertTrue(alert.informativeText.contains("style.css"))
        XCTAssertEqual(alert.buttons.map(\.title), [String(localized: "Cancel"), String(localized: "Discard and Quit")])
        XCTAssertEqual(alert.buttons[0].keyEquivalent, "\r", "Return cancels")
        XCTAssertTrue(alert.buttons[1].hasDestructiveAction)
    }

    func testQuitAlertWithTransfersAndUnsentFiles() {
        let alert = QuitConfirmation.makeAlert(QuitQuestion(transfersRunning: true, unsentFiles: ["index.php"]))

        XCTAssertEqual(alert.messageText, String(localized: "Quit Cargo while transfers are running?"))
        XCTAssertTrue(alert.informativeText.hasPrefix(String(localized: "The running transfers will be cancelled.")))
        XCTAssertTrue(alert.informativeText.contains("index.php"))
        XCTAssertEqual(alert.buttons.last?.title, String(localized: "Discard and Quit"))
    }
}
