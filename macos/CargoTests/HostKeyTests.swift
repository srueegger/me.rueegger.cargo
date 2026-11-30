// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// The host key question: answered exactly once, and "no" unless trusted.
@MainActor
final class HostKeyTests: XCTestCase {
    /// Ask through the bridge (as the core does) in a task of its own.
    private func ask(_ bridge: HostKeyBridge, changed: Bool = false) -> Task<Bool, Never> {
        Task.detached {
            await bridge.verify(host: "files.example.com", port: 2222, keyType: "ssh-ed25519", fingerprint: "SHA256:abc", changed: changed)
        }
    }

    func testHostKeyVerifierAnswersOnce() async throws {
        let model = HostKeyModel()
        let bridge = HostKeyBridge(model: model)

        // Without a window nobody can answer: not trusted
        let unasked = await ask(bridge).value
        XCTAssertFalse(unasked)
        XCTAssertTrue(model.questions.isEmpty)

        model.canAsk = true

        // Trusted; a second answer (the sheet disappearing) changes nothing
        let trusted = ask(bridge)
        try await waitUntil { model.questions.count == 1 }
        let question = try XCTUnwrap(model.questions.first)
        XCTAssertEqual(question.server, "files.example.com:2222")
        XCTAssertEqual(question.keyType, "ssh-ed25519")
        XCTAssertEqual(question.fingerprint, "SHA256:abc")
        XCTAssertFalse(question.changed)
        model.answer(true, id: question.id)
        model.answer(false, id: question.id)
        let trustedValue = await trusted.value
        XCTAssertTrue(trustedValue)
        XCTAssertTrue(model.questions.isEmpty)

        // The sheet goes away without a button: not trusted
        let dismissed = ask(bridge, changed: true)
        try await waitUntil { model.questions.count == 1 }
        let changed = try XCTUnwrap(model.questions.first)
        XCTAssertTrue(changed.changed)
        model.dismissed(changed.id)
        model.answer(true, id: changed.id)
        let dismissedValue = await dismissed.value
        XCTAssertFalse(dismissedValue, "a late answer after dismissal does not trust")

        // The core stops waiting (its timeout drops the call): the question goes
        let abandoned = ask(bridge)
        try await waitUntil { model.questions.count == 1 }
        abandoned.cancel()
        try await waitUntil { model.questions.isEmpty }
        let abandonedValue = await abandoned.value
        XCTAssertFalse(abandonedValue)

        // The window goes: every open question is answered "no"
        let first = ask(bridge)
        let second = ask(bridge, changed: true)
        try await waitUntil { model.questions.count == 2 }
        model.canAsk = false
        let firstValue = await first.value
        let secondValue = await second.value
        XCTAssertFalse(firstValue)
        XCTAssertFalse(secondValue)
        XCTAssertTrue(model.questions.isEmpty)
    }

    func testHostKeyErrorsHaveTheirOwnMessage() {
        XCTAssertEqual(AppModel.message(for: FfiError.HostKeyRejected("Server key not confirmed")), String(localized: "Server key not confirmed"))
        XCTAssertEqual(AppModel.message(for: FfiError.HostKeyRevoked("Server key revoked")), String(localized: "Server key revoked"))
    }
}
