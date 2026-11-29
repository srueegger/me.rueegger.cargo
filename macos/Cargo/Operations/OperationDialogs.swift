// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

/// The questions of the context menu (`src/dialogs/{rename,delete,chmod}_dialog.rs`),
/// as sheets on the window.
@MainActor
enum OperationDialogs {
    struct Permissions {
        var mode: UInt32
        var recursive: Bool
    }

    /// New name for `name`; nil if cancelled. The extension stays out of the
    /// initial selection, and OK needs a changed, non-empty name.
    static func rename(_ name: String, in window: NSWindow?) async -> String? {
        await askName(
            title: String(localized: "Rename"),
            button: String(localized: "Rename"),
            initial: name,
            selectStem: true,
            window: window
        ) { $0 != name }
    }

    static func newFolder(in window: NSWindow?) async -> String? {
        await askName(
            title: String(localized: "New Folder"),
            button: String(localized: "Create"),
            initial: "",
            selectStem: false,
            window: window
        ) { _ in true }
    }

    private static func askName(
        title: String,
        button: String,
        initial: String,
        selectStem: Bool,
        window: NSWindow?,
        accepts: @escaping (String) -> Bool
    ) async -> String? {
        let alert = NSAlert()
        alert.messageText = title
        let ok = alert.addButton(withTitle: button)
        alert.addButton(withTitle: String(localized: "Cancel"))
        let field = NSTextField(string: initial)
        field.frame = NSRect(x: 0, y: 0, width: 260, height: 24)
        alert.accessoryView = field
        alert.window.initialFirstResponder = field

        func valid() -> Bool {
            let text = field.stringValue
            return !text.isEmpty && !text.contains("/") && accepts(text)
        }
        ok.isEnabled = valid()
        let watcher = TextWatcher { ok.isEnabled = valid() }
        NotificationCenter.default.addObserver(
            watcher, selector: #selector(TextWatcher.changed),
            name: NSControl.textDidChangeNotification, object: field
        )
        defer { NotificationCenter.default.removeObserver(watcher) }

        // Selected after the sheet appears; the field editor exists only then
        DispatchQueue.main.async {
            guard let editor = field.currentEditor() else { return }
            let length = selectStem ? (initial as NSString).deletingPathExtension.count : initial.count
            editor.selectedRange = NSRange(location: 0, length: length)
        }
        guard await run(alert, in: window) == .alertFirstButtonReturn, valid() else { return nil }
        return field.stringValue
    }

    /// Confirmation before a permanent delete.
    static func confirmDelete(_ names: [String], in window: NSWindow?) async -> Bool {
        let alert = NSAlert()
        alert.alertStyle = .warning
        if names.count == 1 {
            alert.messageText = String(localized: "Delete '\(names[0])'?")
        } else {
            alert.messageText = String(localized: "Delete \(names.count) items?")
        }
        alert.informativeText = String(localized: "This cannot be undone.")
        let delete = alert.addButton(withTitle: String(localized: "Delete"))
        delete.hasDestructiveAction = true
        let cancel = alert.addButton(withTitle: String(localized: "Cancel"))
        makeCancelDefault(delete: delete, cancel: cancel, in: alert)
        // The default button takes Return; Escape is caught here, as it does
        // not reach a button that is also the default one
        let monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: escapeHandler(cancel: cancel))
        defer { monitor.map(NSEvent.removeMonitor) }
        return await run(alert, in: window) == .alertFirstButtonReturn
    }

    /// Cancel answers Return (default button, as on Linux) and Escape;
    /// Delete has no key equivalent, so no key deletes.
    static func makeCancelDefault(delete: NSButton, cancel: NSButton, in alert: NSAlert) {
        delete.keyEquivalent = ""
        cancel.keyEquivalent = "\u{1b}"
        alert.window.defaultButtonCell = cancel.cell as? NSButtonCell
    }

    /// Escape clicks `cancel` and is consumed; other keys pass.
    static func escapeHandler(cancel: NSButton) -> (NSEvent) -> NSEvent? {
        { [weak cancel] event in
            guard event.keyCode == 53, let cancel else { return event }
            cancel.performClick(nil)
            return nil
        }
    }

    /// The rwx matrix with the octal value (`chmod_dialog.rs`); the recursive
    /// option only for folders. nil if cancelled.
    static func permissions(
        name: String,
        current: String,
        isDir: Bool,
        in window: NSWindow?
    ) async -> Permissions? {
        let alert = NSAlert()
        alert.messageText = String(localized: "Permissions")
        alert.informativeText = name
        alert.addButton(withTitle: String(localized: "Apply"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        let panel = PermissionsPanel(mode: parsePermissions(current), showsRecursive: isDir)
        alert.accessoryView = panel.view
        // An invalid numeric value applies nothing, as on Linux
        guard await run(alert, in: window) == .alertFirstButtonReturn, let mode = panel.mode else { return nil }
        return Permissions(mode: mode, recursive: panel.recursive)
    }

    private static func run(_ alert: NSAlert, in window: NSWindow?) async -> NSApplication.ModalResponse {
        if let window {
            return await alert.beginSheetModal(for: window)
        }
        return alert.runModal()
    }
}

/// Calls back on every edit of the watched text field.
@MainActor
private final class TextWatcher: NSObject {
    let onChange: () -> Void

    init(onChange: @escaping () -> Void) {
        self.onChange = onChange
    }

    @objc func changed() {
        onChange()
    }
}

/// Owner/Group/Public by Read/Write/Execute check boxes plus the octal
/// value, kept in step with each other.
@MainActor
final class PermissionsPanel: NSObject, NSTextFieldDelegate {
    let view = NSView()
    private var boxes: [NSButton] = []
    private let octal = NSTextField()
    private let recursiveBox = NSButton(checkboxWithTitle: String(localized: "Recurse into subdirectories"), target: nil, action: nil)
    /// setuid, setgid and sticky: kept unless a four-digit value changes them.
    private var specialBits: UInt32

    private static let bits: [[UInt32]] = [
        [0o400, 0o200, 0o100],
        [0o040, 0o020, 0o010],
        [0o004, 0o002, 0o001],
    ]

    init(mode: UInt32, showsRecursive: Bool) {
        specialBits = mode & 0o7000
        super.init()
        let titles = [String(localized: "Read"), String(localized: "Write"), String(localized: "Execute")]
        let rows = [String(localized: "Owner"), String(localized: "Group"), String(localized: "Public")]

        let grid = NSGridView()
        grid.rowSpacing = 6
        grid.columnSpacing = 12
        grid.addRow(with: [NSGridCell.emptyContentView] + titles.map { NSTextField(labelWithString: $0) })
        for (index, title) in rows.enumerated() {
            var cells: [NSView] = [NSTextField(labelWithString: title)]
            for column in 0..<3 {
                let box = NSButton(checkboxWithTitle: "", target: self, action: #selector(boxChanged))
                box.tag = index * 3 + column
                boxes.append(box)
                cells.append(box)
            }
            grid.addRow(with: cells)
        }
        grid.column(at: 0).xPlacement = .leading
        for column in 1...3 { grid.column(at: column).xPlacement = .center }

        octal.delegate = self
        octal.alignment = .right
        octal.font = .monospacedSystemFont(ofSize: NSFont.systemFontSize, weight: .regular)
        octal.widthAnchor.constraint(equalToConstant: 60).isActive = true
        let octalRow = NSStackView(views: [NSTextField(labelWithString: String(localized: "Numeric value")), octal])
        octalRow.spacing = 8

        recursiveBox.isHidden = !showsRecursive
        let stack = NSStackView(views: [grid, octalRow] + (showsRecursive ? [recursiveBox] : []))
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10
        stack.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: view.leadingAnchor),
            stack.topAnchor.constraint(equalTo: view.topAnchor),
            stack.bottomAnchor.constraint(equalTo: view.bottomAnchor),
            stack.trailingAnchor.constraint(equalTo: view.trailingAnchor),
        ])
        view.frame = NSRect(origin: .zero, size: stack.fittingSize)
        set(mode & 0o777)
    }

    var recursive: Bool {
        recursiveBox.state == .on && !recursiveBox.isHidden
    }

    /// The mode to apply: the numeric field, up to 0o7777 like
    /// `chmod_dialog.rs`. nil while the field holds no valid value.
    var mode: UInt32? {
        guard let value = UInt32(octal.stringValue, radix: 8), value <= 0o7777 else { return nil }
        return value
    }

    /// The numeric field; setting it acts like typing.
    var octalValue: String {
        get { octal.stringValue }
        set {
            octal.stringValue = newValue
            applyOctal()
        }
    }

    private var matrixMode: UInt32 {
        var mode: UInt32 = 0
        for (index, box) in boxes.enumerated() where box.state == .on {
            mode |= Self.bits[index / 3][index % 3]
        }
        return mode
    }

    private func set(_ mode: UInt32) {
        for (index, box) in boxes.enumerated() {
            box.state = mode & Self.bits[index / 3][index % 3] != 0 ? .on : .off
        }
        showOctal()
    }

    /// Three digits, or four when setuid, setgid or sticky is set.
    private func showOctal() {
        let value = specialBits | matrixMode
        octal.stringValue = String(value, radix: 8).leftPad(to: specialBits == 0 ? 3 : 4)
    }

    @objc private func boxChanged() {
        showOctal()
    }

    /// Typing octal digits sets the boxes.
    func controlTextDidChange(_ notification: Notification) {
        applyOctal()
    }

    private func applyOctal() {
        guard let value = mode else { return }
        specialBits = value & 0o7000
        for (index, box) in boxes.enumerated() {
            box.state = value & Self.bits[index / 3][index % 3] != 0 ? .on : .off
        }
    }
}

private extension String {
    func leftPad(to length: Int) -> String {
        String(repeating: "0", count: max(0, length - count)) + self
    }
}
