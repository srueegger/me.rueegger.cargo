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

/// File operations of the context menus (`src/window/file_operations.rs`).
final class OperationsTests: XCTestCase {
    /// The rules of `parse_permissions` in `src/dialogs/chmod_dialog.rs`.
    func testParsePermissionsMatchesLinux() {
        XCTAssertEqual(parsePermissions(""), 0o644)
        XCTAssertEqual(parsePermissions("755"), 0o755)
        XCTAssertEqual(parsePermissions("100644"), 0o644)
        XCTAssertEqual(parsePermissions("4755"), 0o4755)
        XCTAssertEqual(parsePermissions("rwxr-xr-x"), 0o755)
        XCTAssertEqual(parsePermissions("-rw-r--r--"), 0o644)
        XCTAssertEqual(parsePermissions("drwxr-xr-x"), 0o755)
        XCTAssertEqual(parsePermissions("rwsr-sr-t"), 0o755)
        XCTAssertEqual(parsePermissions("---------"), 0)
        XCTAssertEqual(parsePermissions("rwxrwxrwx"), 0o777)
        XCTAssertEqual(parsePermissions("rwx"), 0o644)
        XCTAssertEqual(parsePermissions("garbage"), 0o644)
    }

    func testLocalRenameAndDelete() async throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("cargo-ops-\(UUID().uuidString)").path
        defer { try? FileManager.default.removeItem(atPath: root) }
        let ops = LocalOperations()
        let fm = FileManager.default

        try await ops.makeDirectory(root)
        try await ops.makeDirectory(root + "/sub")
        try Data("x".utf8).write(to: URL(fileURLWithPath: root + "/sub/a.txt"))

        try await ops.rename(from: root + "/sub", to: root + "/moved")
        XCTAssertFalse(fm.fileExists(atPath: root + "/sub"))
        XCTAssertTrue(fm.fileExists(atPath: root + "/moved/a.txt"))

        try await ops.setPermissions(root + "/moved", mode: 0o700, recursive: true)
        let mode = try fm.attributesOfItem(atPath: root + "/moved/a.txt")[.posixPermissions] as? Int
        XCTAssertEqual(mode, 0o700)

        try await ops.delete(root + "/moved", isDir: true)
        XCTAssertFalse(fm.fileExists(atPath: root + "/moved"))
    }

    func testRemoteMkdirRenameDelete() async throws {
        let connection = testMemoryConnection()
        let ops = RemoteOperations(connection: connection)

        try await ops.makeDirectory("/srv/docs")
        try await ops.rename(from: "/srv/docs", to: "/srv/papers")
        var names = try await connection.listDir(path: "/srv").map(\.name)
        XCTAssertEqual(names, ["papers"])

        try await ops.delete("/srv/papers", isDir: true)
        names = try await connection.listDir(path: "/srv").map(\.name)
        XCTAssertEqual(names, [])
    }
}

/// The delete confirmation must never delete from the keyboard.
@MainActor
final class DeleteAlertKeyTests: XCTestCase {
    private final class Spy: NSObject {
        var clicks: [String] = []
        @objc func cancel(_ sender: Any?) { clicks.append("cancel") }
        @objc func delete(_ sender: Any?) { clicks.append("delete") }
    }

    private func key(_ characters: String, code: UInt16, window: NSWindow) -> NSEvent {
        NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil,
            characters: characters, charactersIgnoringModifiers: characters,
            isARepeat: false, keyCode: code
        )!
    }

    func testReturnAndEscapeCancelNeverDelete() {
        let alert = NSAlert()
        let delete = alert.addButton(withTitle: "Delete")
        let cancel = alert.addButton(withTitle: "Cancel")
        OperationDialogs.makeCancelDefault(delete: delete, cancel: cancel, in: alert)
        let spy = Spy()
        delete.target = spy
        delete.action = #selector(Spy.delete)
        cancel.target = spy
        cancel.action = #selector(Spy.cancel)
        let window = alert.window

        XCTAssertEqual(delete.keyEquivalent, "")
        _ = window.performKeyEquivalent(with: key("\r", code: 36, window: window))
        let handled = OperationDialogs.escapeHandler(cancel: cancel)(key("\u{1b}", code: 53, window: window))
        XCTAssertNil(handled)
        let other = key("x", code: 7, window: window)
        XCTAssertNotNil(OperationDialogs.escapeHandler(cancel: cancel)(other))
        XCTAssertEqual(spy.clicks, ["cancel", "cancel"])
    }
}

/// "New Folder" carries ⇧⌘N in the context menu and the list reacts to it.
@MainActor
final class NewFolderShortcutTests: XCTestCase {
    private func controller(side: Side = .local) -> FileTableController {
        let model = FileListModel(side: side, source: LocalSource(), path: NSTemporaryDirectory())
        let controller = FileTableController(model: model)
        _ = controller.view
        return controller
    }

    func testNewFolderHasShortcut() throws {
        let controller = controller()
        let menu = NSMenu()
        controller.menuNeedsUpdate(menu)

        let item = try XCTUnwrap(menu.items.first { $0.title == String(localized: "New Folder") })
        XCTAssertEqual(item.keyEquivalent, "n")
        XCTAssertEqual(item.keyEquivalentModifierMask, [.command, .shift])
    }

    func testTableHandlesTheShortcut() {
        let table = FileTable()
        var asked = 0
        table.onNewFolder = { asked += 1 }
        let event = NSEvent.keyEvent(
            with: .keyDown, location: .zero, modifierFlags: [.command, .shift], timestamp: 0,
            windowNumber: 0, context: nil, characters: "N", charactersIgnoringModifiers: "N",
            isARepeat: false, keyCode: 45
        )!
        table.keyDown(with: event)
        XCTAssertEqual(asked, 1)
    }

    func testEditOnlyForOneRemoteFile() throws {
        let model = FileListModel(side: .remote, source: LocalSource(), path: "/srv")
        model.onEdit = { _ in }
        let controller = FileTableController(model: model)
        _ = controller.view
        XCTAssertTrue(FileTableController.canEdit([entry("a.txt")], in: model))
        XCTAssertFalse(FileTableController.canEdit([entry("docs", dir: true)], in: model))
        XCTAssertFalse(FileTableController.canEdit([entry("a.txt"), entry("b.txt")], in: model))
        let local = FileListModel(side: .local, source: LocalSource(), path: "/")
        XCTAssertFalse(FileTableController.canEdit([entry("a.txt")], in: local))
    }
}
