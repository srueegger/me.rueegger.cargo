// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// A question raised while another sheet is up or going away is presented
/// once the window is free, never dropped.
@MainActor
final class SheetPresenterTests: XCTestCase {
    private let sitesPath = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-sheets-\(UUID().uuidString).json")
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-sheets-\(UUID().uuidString)")

    override func setUpWithError() throws {
        setenv("CARGO_SITES_PATH", sitesPath.path, 1)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try Data("a".utf8).write(to: directory.appendingPathComponent("a.txt"))
    }

    override func tearDownWithError() throws {
        unsetenv("CARGO_SITES_PATH")
        try? FileManager.default.removeItem(at: sitesPath)
        try? FileManager.default.removeItem(at: directory)
    }

    private func site() -> FfiSite {
        FfiSite(
            id: "s1", name: "Server", protocol: .sftp, host: "files.example.com", port: 22,
            username: "me", auth: .password, localDir: nil, remoteDir: nil, syncBrowsing: false
        )
    }

    private func ask(_ model: AppModel) -> Task<Bool, Never> {
        let bridge = HostKeyBridge(model: model.hostKeys)
        return Task.detached {
            await bridge.verify(host: "files.example.com", port: 22, keyType: "ssh-ed25519", fingerprint: "SHA256:abc", changed: false)
        }
    }

    func testHostKeyAfterThePasswordSheetIsNotLost() async throws {
        let model = AppModel()
        model.hostKeys.canAsk = true
        let sheets = SheetPresenter(dismissTimeout: .seconds(60))

        model.passwordPrompt = site()
        sheets.refresh(model)
        XCTAssertEqual(sheets.presented?.id, "password-s1")

        // Connect: the sheet closes itself and the handshake asks at once,
        // while the sheet is still going away
        sheets.userDismissed(model)
        XCTAssertNil(model.passwordPrompt)
        let answer = ask(model)
        try await waitUntil { model.hostKeys.questions.count == 1 }
        sheets.refresh(model)
        XCTAssertNil(sheets.presented, "nothing is presented while a sheet goes away")
        XCTAssertTrue(sheets.isDismissing)

        // Gone: now the question is presented
        sheets.didDismiss(model)
        let question = try XCTUnwrap(model.hostKeys.questions.first)
        XCTAssertEqual(sheets.presented?.id, MainSheet.hostKey(question).id)

        // Trust; the sheet closes, a second answer changes nothing
        model.hostKeys.answer(true, id: question.id)
        sheets.refresh(model)
        XCTAssertNil(sheets.presented)
        sheets.userDismissed(model)
        model.hostKeys.answer(false, id: question.id)
        let trusted = await answer.value
        XCTAssertTrue(trusted)
        sheets.didDismiss(model)
        XCTAssertNil(sheets.presented)
        XCTAssertFalse(sheets.isDismissing)
    }

    func testHostKeyWaitsForAnOpenConflictSheet() async throws {
        var rounds = 0
        let transfers = TransferQueueModel { _ in rounds += 1 }
        transfers.canAskConflicts = true
        let model = AppModel(transfers: transfers)
        model.hostKeys.canAsk = true
        let sheets = SheetPresenter(dismissTimeout: .seconds(60))
        let connection = testMemoryConnection()
        transfers.attach(connection)
        let upload = FfiTransferRequest(
            filename: "a.txt", localPath: directory.appendingPathComponent("a.txt").path,
            remotePath: "/srv/a.txt", direction: .upload
        )
        XCTAssertTrue(transfers.enqueue([upload], for: connection))
        try await waitUntil { rounds == 1 }
        XCTAssertTrue(transfers.enqueue([upload], for: connection))
        try await waitUntil { transfers.conflicts.count == 1 }
        sheets.refresh(model)
        let conflict = try XCTUnwrap(transfers.conflicts.first)
        XCTAssertEqual(sheets.presented?.id, MainSheet.conflict(conflict).id)

        // A host key question while the conflict sheet is up waits
        let answer = ask(model)
        try await waitUntil { model.hostKeys.questions.count == 1 }
        sheets.refresh(model)
        XCTAssertEqual(sheets.presented?.id, MainSheet.conflict(conflict).id)

        // The conflict is answered; once its sheet is gone the question shows
        transfers.answerConflict(FfiConflictAnswer(action: .skip, applyToQueue: false), id: conflict.id)
        sheets.refresh(model)
        XCTAssertNil(sheets.presented)
        sheets.didDismiss(model)
        let question = try XCTUnwrap(model.hostKeys.questions.first)
        XCTAssertEqual(sheets.presented?.id, MainSheet.hostKey(question).id)

        // Closed without a button: not trusted, exactly once
        sheets.userDismissed(model)
        model.hostKeys.answer(true, id: question.id)
        let trusted = await answer.value
        XCTAssertFalse(trusted)
        XCTAssertTrue(model.hostKeys.questions.isEmpty)
    }

    func testMissingDismissCallbackDoesNotBlockTheNextSheet() async throws {
        let model = AppModel()
        model.hostKeys.canAsk = true
        let sheets = SheetPresenter(dismissTimeout: .milliseconds(50))
        model.passwordPrompt = site()
        sheets.refresh(model)
        sheets.userDismissed(model)

        let answer = ask(model)
        try await waitUntil { model.hostKeys.questions.count == 1 }
        sheets.refresh(model)
        XCTAssertNil(sheets.presented)
        // No `didDismiss` from SwiftUI: the fallback presents it anyway
        try await waitUntil { sheets.presented != nil }
        let question = try XCTUnwrap(model.hostKeys.questions.first)
        XCTAssertEqual(sheets.presented?.id, MainSheet.hostKey(question).id)
        model.hostKeys.answer(false, id: question.id)
        let trusted = await answer.value
        XCTAssertFalse(trusted)
    }
}
