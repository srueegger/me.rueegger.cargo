// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

/// Editing a server file: download, open in the editor, ask on save,
/// upload; closing and disconnecting with unsent changes ask first.
@MainActor
final class EditSessionsModelTests: XCTestCase {
    private let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-edit-test-\(UUID().uuidString)")
    private var cacheRoot: URL { directory.appendingPathComponent("cache") }
    private var opened: [URL] = []
    private var transfers: TransferQueueModel!
    private var edits: EditSessionsModel!
    private var connection: FfiConnection!

    override func setUp() async throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        opened = []
        edits = EditSessionsModel(cacheRoot: cacheRoot, opener: { [weak self] url in self?.opened.append(url) })
        edits.canAsk = true
        transfers = TransferQueueModel { _ in }
        transfers.edits = edits
        connection = testMemoryConnection()
        transfers.attach(connection)
        try await put("index.php", "<?php echo 1;")
    }

    override func tearDown() async throws {
        edits.discardAll()
        transfers.detach()
        try? FileManager.default.removeItem(at: directory)
    }

    /// Upload a file to `/srv` of the in-memory server.
    private func put(_ name: String, _ content: String) async throws {
        let local = directory.appendingPathComponent("upload-\(name)")
        try Data(content.utf8).write(to: local)
        let request = FfiTransferRequest(
            filename: name, localPath: local.path, remotePath: "/srv/\(name)", direction: .upload, overwrite: .always
        )
        let outcome = await transfers.enqueueFrontAndWait([request], for: connection)
        XCTAssertEqual(outcome, .completed)
    }

    /// The server file's content, downloaded.
    private func serverContent(_ name: String) async throws -> String {
        let local = directory.appendingPathComponent("download-\(UUID().uuidString)")
        try await connection.download(remote: "/srv/\(name)", local: local.path)
        return try String(contentsOf: local, encoding: .utf8)
    }

    /// Polls `condition` for up to five seconds (the watcher waits one).
    private func eventually(
        _ condition: () -> Bool,
        file: StaticString = #filePath,
        line: UInt = #line
    ) async throws {
        for _ in 0..<250 {
            if condition() { return }
            try await Task.sleep(for: .milliseconds(20))
        }
        XCTFail("condition not met in time", file: file, line: line)
    }

    private func session() -> FfiEditSessionInfo? {
        edits.sessions.first
    }

    /// Open `index.php` and wait until the editor was asked to show it.
    private func openIndex() async throws -> FfiEditSessionInfo {
        XCTAssertNotNil(edits.edit(remotePath: "/srv/index.php"))
        try await eventually { !opened.isEmpty && session()?.state == .open }
        return try XCTUnwrap(session())
    }

    /// Save in the editor, refuse the upload: the session has unsent changes.
    private func makeDirty(_ info: FfiEditSessionInfo) async throws {
        try Data("<?php echo 2;".utf8).write(to: URL(fileURLWithPath: info.localPath), options: .atomic)
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.cancel, id: edits.questions[0].id)
        try await eventually { session()?.state == .dirty }
    }

    func testOpenFileCallsWorkspace() async throws {
        let info = try await openIndex()

        XCTAssertEqual(opened.count, 1)
        let url = try XCTUnwrap(opened.first)
        XCTAssertEqual(url.lastPathComponent, "index.php", "the name stays, for the editor")
        XCTAssertEqual(url.path, info.localPath)
        XCTAssertEqual(
            url.deletingLastPathComponent().deletingLastPathComponent().standardizedFileURL.path,
            cacheRoot.standardizedFileURL.path,
            "one folder per session in the cache"
        )
        XCTAssertEqual(try String(contentsOf: url, encoding: .utf8), "<?php echo 1;")
        XCTAssertEqual(info.siteKey, connection.hostLabel())

        // The same file again: the editor opens again, no second session
        XCTAssertEqual(edits.edit(remotePath: "/srv/index.php"), info.id)
        try await eventually { opened.count == 2 }
        XCTAssertEqual(edits.sessions.count, 1)
    }

    func testSaveAsksAndUploads() async throws {
        let info = try await openIndex()

        try Data("<?php echo 2;".utf8).write(to: URL(fileURLWithPath: info.localPath), options: .atomic)
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .upload("index.php"))
        edits.answer(.upload(dontAskAgain: true), id: edits.questions[0].id)

        try await eventually { session()?.state == .open && session()?.autoUpload == true }
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")

        // "Don't ask again": the next save uploads without a question
        try Data("<?php echo 3;".utf8).write(to: URL(fileURLWithPath: info.localPath), options: .atomic)
        var again = ""
        for _ in 0..<250 where again != "<?php echo 3;" {
            try await Task.sleep(for: .milliseconds(20))
            again = try await serverContent("index.php")
        }
        XCTAssertEqual(again, "<?php echo 3;")
        XCTAssertTrue(edits.questions.isEmpty, "no question with \"Don't ask again\"")
        try await eventually { session()?.state == .open }
    }

    func testQuestionWithoutWindowSkipsUpload() async throws {
        let info = try await openIndex()
        edits.canAsk = false

        try Data("<?php echo 2;".utf8).write(to: URL(fileURLWithPath: info.localPath), options: .atomic)
        try await eventually { session()?.state == .dirty }
        XCTAssertTrue(edits.questions.isEmpty)
        XCTAssertEqual(edits.unsent.map(\.filename), ["index.php"])
    }

    func testRowUploadSendsWithoutQuestion() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        edits.upload(info.id)
        try await eventually { session()?.state == .open }
        XCTAssertTrue(edits.questions.isEmpty)
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")
    }

    func testCloseWithUnsentChangesAsks() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        // Cancel keeps the session
        let first = Task { await edits.close(info.id) }
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .unsent(["index.php"], canUpload: true))
        edits.answer(.cancel, id: edits.questions[0].id)
        await first.value
        XCTAssertEqual(edits.sessions.map(\.id), [info.id])

        // Discard ends it and deletes its folder
        let second = Task { await edits.close(info.id) }
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.discard, id: edits.questions[0].id)
        await second.value
        try await eventually { edits.sessions.isEmpty }
        let folder = URL(fileURLWithPath: info.localPath).deletingLastPathComponent()
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder.path))
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 1;", "nothing was uploaded")
    }

    func testCloseWithUploadEndsOnceUploaded() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        let close = Task { await edits.close(info.id) }
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.upload(dontAskAgain: false), id: edits.questions[0].id)
        await close.value

        try await eventually { edits.sessions.isEmpty }
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")
    }

    func testCloseAsksAboutASaveNotReportedYet() async throws {
        let info = try await openIndex()
        // Saved in the editor; the watcher's quiet second has not passed
        try Data("<?php echo 2;".utf8).write(to: URL(fileURLWithPath: info.localPath), options: .atomic)
        XCTAssertEqual(edits.unsent.map(\.filename), ["index.php"])

        let close = Task { await edits.close(info.id) }
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .unsent(["index.php"], canUpload: true))
        edits.answer(.upload(dontAskAgain: false), id: edits.questions[0].id)
        await close.value

        try await eventually { edits.sessions.isEmpty }
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")
    }

    func testCloseOfDisconnectedSessionOffersNoUpload() async throws {
        let info = try await openIndex()
        try await makeDirty(info)
        transfers.detach()
        try await eventually { session()?.state == .disconnected }

        let close = Task { await edits.close(info.id) }
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .unsent(["index.php"], canUpload: false))
        edits.answer(.cancel, id: edits.questions[0].id)
        await close.value
        XCTAssertEqual(session()?.state, .disconnected)
    }

    func testUnwatchableFolderIsReported() async throws {
        var errors: [String] = []
        edits.onError = { errors.append($0) }
        // A session folder that is gone before the watcher starts
        edits.openFile(99, localPath: directory.appendingPathComponent("gone/index.php").path)
        XCTAssertEqual(errors.count, 1)
        XCTAssertTrue(errors[0].contains("index.php"), errors[0])
        XCTAssertEqual(opened.count, 1, "the editor still opens")
    }

    func testCloseWithoutChangesDoesNotAsk() async throws {
        _ = try await openIndex()
        await edits.close(try XCTUnwrap(session()).id)
        XCTAssertTrue(edits.questions.isEmpty)
        try await eventually { edits.sessions.isEmpty }
    }

    func testEndingWithoutChangesDoesNotAsk() async throws {
        _ = try await openIndex()
        let end = await edits.confirmEnd()
        XCTAssertTrue(end)
        XCTAssertTrue(edits.questions.isEmpty)
    }

    func testEndingWithCancelKeepsTheConnection() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        let end = Task { await edits.confirmEnd() }
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .unsent(["index.php"], canUpload: true))
        edits.answer(.cancel, id: edits.questions[0].id)
        let ended = await end.value
        XCTAssertFalse(ended)
        XCTAssertEqual(session()?.state, .dirty)
    }

    func testDisconnectWithUploadSendsAfterDetaching() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        let end = Task { await edits.confirmEnd() }
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.upload(dontAskAgain: false), id: edits.questions[0].id)
        let ended = await end.value
        XCTAssertTrue(ended)
        // Detached at once: the edit sessions hold the queue until the
        // upload is done
        transfers.detach()

        try await eventually { edits.sessions.isEmpty }
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")
    }

    func testForeignChangeAfterDisconnectStillAsksAndOverwrites() async throws {
        var released = 0
        transfers.onRelease = { _ in released += 1 }
        let info = try await openIndex()
        try await makeDirty(info)
        // Someone else changes the server file (another size, so it shows)
        try await put("index.php", "<?php echo 'theirs';")

        let end = Task { await edits.confirmEnd() }
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.upload(dontAskAgain: false), id: edits.questions[0].id)
        let ended = await end.value
        XCTAssertTrue(ended)
        transfers.detach()

        // The worker skips the upload and the question comes anyway; the
        // detached queue and its connection stay meanwhile
        try await eventually { !edits.questions.isEmpty }
        XCTAssertEqual(edits.questions[0].kind, .overwrite("index.php"))
        try await Task.sleep(for: .milliseconds(200))
        XCTAssertEqual(released, 0, "the connection is kept while the question is open")

        edits.answer(.overwrite, id: edits.questions[0].id)
        try await eventually { edits.sessions.isEmpty }
        let content = try await serverContent("index.php")
        XCTAssertEqual(content, "<?php echo 2;")
        try await eventually { released == 1 }
    }

    func testDisconnectWithDiscardEndsSessions() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        let end = Task { await edits.confirmEnd() }
        try await eventually { !edits.questions.isEmpty }
        edits.answer(.discard, id: edits.questions[0].id)
        let ended = await end.value
        XCTAssertTrue(ended)
        try await eventually { edits.sessions.isEmpty }
    }

    func testConnectionLossKeepsUnsentChanges() async throws {
        let info = try await openIndex()
        try await makeDirty(info)

        // A connection error detaches without asking
        transfers.detach()
        try await eventually { session()?.state == .disconnected }
        XCTAssertTrue(FileManager.default.fileExists(atPath: info.localPath))
        XCTAssertEqual(edits.unsent.map(\.filename), ["index.php"])

        // Back on the same site: Upload works again
        transfers.attach(connection)
        try await eventually { session()?.state == .dirty }
    }

    func testFailedFirstDownloadReportsTheError() async throws {
        var errors: [String] = []
        edits.onError = { errors.append($0) }

        XCTAssertNotNil(edits.edit(remotePath: "/srv/missing.txt"))
        try await eventually { !errors.isEmpty }
        XCTAssertTrue(edits.sessions.isEmpty)
        XCTAssertTrue(opened.isEmpty)
    }

    func testStateLabels() {
        XCTAssertEqual(EditSessionsModel.stateLabel(.opening), String(localized: "Opening"))
        XCTAssertEqual(EditSessionsModel.stateLabel(.dirty), String(localized: "Changes not uploaded"))
        XCTAssertEqual(EditSessionsModel.stateLabel(.failed(error: "denied")), String(localized: "Failed: \("denied")"))
        XCTAssertTrue(EditSessionsModel.canUpload(.dirty))
        XCTAssertTrue(EditSessionsModel.canUpload(.failed(error: "x")))
        XCTAssertFalse(EditSessionsModel.canUpload(.open))
        XCTAssertFalse(EditSessionsModel.canUpload(.disconnected))
    }

    func testGermanTexts() throws {
        let path = try XCTUnwrap(Bundle.main.path(forResource: "de", ofType: "lproj"))
        let bundle = try XCTUnwrap(Bundle(path: path))
        let expected = [
            "Edited Files": "Bearbeitete Dateien",
            "Changes Not Uploaded": "Nicht hochgeladene Änderungen",
            "Discard and Quit": "Verwerfen und beenden",
            "Don't Upload": "Nicht hochladen",
            "“%@” was changed": "„%@“ wurde geändert",
            "edit.state.paused": "Pausiert",
            "edit.state.disconnected": "Verbindung getrennt",
            "Changes to these files were not uploaded: %@": "Änderungen an diesen Dateien wurden nicht hochgeladen: %@",
            "Cargo cannot notice saves of “%@” (%@). Close it under Edited Files to upload your changes.":
                "Cargo kann Speichervorgänge von „%@“ nicht erkennen (%@). Schliessen Sie die Datei unter „Bearbeitete Dateien“, um Ihre Änderungen hochzuladen.",
        ]
        for (key, value) in expected {
            XCTAssertEqual(bundle.localizedString(forKey: key, value: nil, table: nil), value, key)
        }
    }
}
