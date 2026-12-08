// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import Observation
import UniformTypeIdentifiers

/// Table with keyboard activation: Return or ⌘↓ opens, ⌘↑ or Backspace goes
/// up (Backspace as on Linux), Space toggles Quick Look, ⇧⌘N makes a folder.
final class FileTable: NSTableView {
    var onActivate: (() -> Void)?
    var onUp: (() -> Void)?
    var onQuickLook: (() -> Void)?
    var onNewFolder: (() -> Void)?

    override func keyDown(with event: NSEvent) {
        let modifiers = event.modifierFlags.intersection([.command, .shift, .option, .control])
        switch (event.specialKey, modifiers) {
        case (.carriageReturn?, []), (.enter?, []), (.downArrow?, [.command]):
            onActivate?()
        case (.upArrow?, [.command]), (.delete?, []), (.backspace?, []):
            onUp?()
        case (nil, []) where event.charactersIgnoringModifiers == " ":
            onQuickLook?()
        // No menu of the menu bar has ⇧⌘N, so it arrives here; the context
        // menu only shows it
        case (nil, [.command, .shift]) where event.charactersIgnoringModifiers?.lowercased() == "n":
            onNewFolder?()
        default:
            super.keyDown(with: event)
        }
    }
}

/// One file list: Name (with icon), Size, Modified, Permissions; sortable,
/// multiple selection, double-click opens folders or activates files.
/// Rows drag into the other list to transfer them, and to and from the
/// Finder; Space shows them in Quick Look (`QuickLook.swift`). The context
/// menu is in `FileTableController+Menu.swift`.
final class FileTableController: NSViewController, NSTableViewDataSource, NSTableViewDelegate, NSMenuDelegate {
    let model: FileListModel
    let tableView = FileTable()
    /// Quick Look state (`QuickLook.swift`).
    var controlsPreview = false
    var previewGeneration = 0
    var previewItems: [URL] = []
    /// Downloads for the panel's current items.
    var previewTask: Task<Void, Never>?
    private var rows: [FfiEntry] = []
    private var shownPath: String?
    private var icons: [String: NSImage] = [:]

    private static let dateFormatter: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateFormat = "yyyy-MM-dd HH:mm"
        return formatter
    }()

    init(model: FileListModel) {
        self.model = model
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    override func loadView() {
        addColumn(.name, title: String(localized: "Name"), width: 200, minWidth: 120)
        addColumn(.size, title: String(localized: "Size"), width: 70, minWidth: 50)
        addColumn(.modified, title: String(localized: "Modified"), width: 125, minWidth: 80)
        addColumn(.permissions, title: String(localized: "Permissions"), width: 60, minWidth: 50)

        tableView.allowsMultipleSelection = true
        tableView.usesAlternatingRowBackgroundColors = true
        tableView.columnAutoresizingStyle = .firstColumnOnlyAutoresizingStyle
        tableView.style = .fullWidth
        tableView.rowHeight = 22
        tableView.dataSource = self
        tableView.delegate = self
        tableView.target = self
        tableView.doubleAction = #selector(activateClickedRow)
        tableView.onActivate = { [weak self] in self?.activateSelectedRow() }
        tableView.onUp = { [weak self] in
            guard let model = self?.model else { return }
            Task { await model.up() }
        }
        tableView.onQuickLook = { [weak self] in self?.toggleQuickLook() }
        tableView.onNewFolder = { [weak self] in
            guard let self, self.model.operations != nil else { return }
            self.newFolder()
        }
        let menu = NSMenu()
        menu.delegate = self
        tableView.menu = menu
        tableView.registerForDraggedTypes([.cargoEntry, .fileURL])
        tableView.setDraggingSourceOperationMask(.copy, forLocal: true)
        tableView.setDraggingSourceOperationMask(.copy, forLocal: false)
        tableView.sortDescriptors = model.sort.map {
            NSSortDescriptor(key: $0.column.rawValue, ascending: $0.ascending)
        }

        let scrollView = NSScrollView()
        scrollView.documentView = tableView
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = true
        scrollView.autohidesScrollers = true
        view = scrollView

        refresh()
        observeModel()
    }

    private func addColumn(_ column: SortKey.Column, title: String, width: CGFloat, minWidth: CGFloat) {
        let tableColumn = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(column.rawValue))
        tableColumn.title = title
        tableColumn.width = width
        tableColumn.minWidth = minWidth
        tableColumn.sortDescriptorPrototype = NSSortDescriptor(key: column.rawValue, ascending: true)
        if column == .size {
            tableColumn.headerCell.alignment = .right
        }
        tableView.addTableColumn(tableColumn)
    }

    // MARK: Model

    /// Rebuild the rows whenever the listing or the sort order changes.
    private func observeModel() {
        withObservationTracking {
            _ = model.entries
            _ = model.sort
        } onChange: { [weak self] in
            Task { @MainActor [weak self] in
                self?.refresh()
                self?.observeModel()
            }
        }
    }

    /// New rows, keeping the selection by name; a new folder scrolls to the top.
    private func refresh() {
        let selected = model.selectedNames
        rows = model.sorted()
        tableView.reloadData()
        if !selected.isEmpty {
            let indexes = IndexSet(rows.indices.filter { selected.contains(rows[$0].name) })
            tableView.selectRowIndexes(indexes, byExtendingSelection: false)
        }
        if shownPath != model.path {
            shownPath = model.path
            tableView.scrollRowToVisible(0)
        }
    }

    // MARK: Activation

    @objc private func activateClickedRow() {
        let row = tableView.clickedRow
        guard rows.indices.contains(row) else { return }
        activate(rows[row])
    }

    private func activateSelectedRow() {
        let row = tableView.selectedRow
        guard rows.indices.contains(row) else { return }
        activate(rows[row])
    }

    private func activate(_ entry: FfiEntry) {
        let model = model
        Task { await model.activate(entry) }
    }

    /// Selected rows in table order.
    var selectedRows: [FfiEntry] {
        tableView.selectedRowIndexes.compactMap { rows.indices.contains($0) ? rows[$0] : nil }
    }

    // MARK: NSTableViewDataSource

    func numberOfRows(in tableView: NSTableView) -> Int {
        rows.count
    }

    func tableView(_ tableView: NSTableView, sortDescriptorsDidChange oldDescriptors: [NSSortDescriptor]) {
        let keys = tableView.sortDescriptors.compactMap { descriptor -> SortKey? in
            guard let key = descriptor.key, let column = SortKey.Column(rawValue: key) else { return nil }
            return SortKey(column: column, ascending: descriptor.ascending)
        }
        if keys != model.sort {
            model.sort = keys
        }
    }

    // MARK: Drag and drop

    /// Local rows carry their file URL, remote rows a file promise; both
    /// carry the entry for the other list.
    func tableView(_ tableView: NSTableView, pasteboardWriterForRow row: Int) -> (any NSPasteboardWriting)? {
        guard rows.indices.contains(row) else { return nil }
        let entry = rows[row]
        let drag = EntryDrag(side: model.side, path: model.path, names: [entry.name], isDir: [entry.isDir])
        switch model.side {
        case .local:
            let item = drag.pasteboardItem()
            let url = URL(fileURLWithPath: FileListModel.child(entry.name, of: model.path), isDirectory: entry.isDir)
            item.setString(url.absoluteString, forType: .fileURL)
            return item
        case .remote:
            guard let write = model.onPromise else { return drag.pasteboardItem() }
            let selection = FfiSelection(name: entry.name, isDir: entry.isDir)
            let dir = model.path
            return RemoteEntryPromise(entry: entry, drag: drag) { url in
                try await write(selection, dir, url)
            }
        }
    }

    /// Entries of the other list and files from the Finder drop onto the
    /// whole table.
    func tableView(
        _ tableView: NSTableView,
        validateDrop info: any NSDraggingInfo,
        proposedRow row: Int,
        proposedDropOperation dropOperation: NSTableView.DropOperation
    ) -> NSDragOperation {
        if let drag = EntryDrag.read(from: info.draggingPasteboard) {
            guard drag.side != model.side else { return [] }
        } else {
            guard !Self.fileURLs(in: info.draggingPasteboard).isEmpty,
                  model.side == .local || model.onFileDrop != nil else { return [] }
        }
        tableView.setDropRow(-1, dropOperation: .on)
        return .copy
    }

    func tableView(
        _ tableView: NSTableView,
        acceptDrop info: any NSDraggingInfo,
        row: Int,
        dropOperation: NSTableView.DropOperation
    ) -> Bool {
        if let drag = EntryDrag.read(from: info.draggingPasteboard) {
            return model.onDrop?(drag) ?? false
        }
        let urls = Self.fileURLs(in: info.draggingPasteboard)
        guard !urls.isEmpty else { return false }
        switch model.side {
        case .remote:
            return model.onFileDrop?(urls) ?? false
        case .local:
            copyIntoFolder(urls)
            return true
        }
    }

    private static func fileURLs(in pasteboard: NSPasteboard) -> [URL] {
        let objects = pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true])
        return (objects as? [URL]) ?? []
    }

    /// Finder files dropped on the local list: copy them here, asking for
    /// names that exist.
    private func copyIntoFolder(_ urls: [URL]) {
        let model = model
        let dir = URL(fileURLWithPath: model.path, isDirectory: true)
        Task {
            do {
                try await LocalDrop.copy(urls, into: dir) { [weak self] name in
                    await self?.askReplace(name) ?? .cancel
                }
            } catch {
                await model.reload()
                model.status = String(localized: "Error: \(AppModel.message(for: error))")
                return
            }
            await model.reload()
        }
    }

    private func askReplace(_ name: String) async -> LocalDrop.Choice {
        let alert = NSAlert()
        alert.messageText = String(localized: "File already exists")
        alert.informativeText = String(
            localized: "The file '\(name)' already exists at the destination. What would you like to do?"
        )
        alert.addButton(withTitle: String(localized: "Replace"))
        alert.addButton(withTitle: String(localized: "Keep Both"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        let response: NSApplication.ModalResponse
        if let window = view.window {
            response = await alert.beginSheetModal(for: window)
        } else {
            response = alert.runModal()
        }
        switch response {
        case .alertFirstButtonReturn:
            return .replace
        case .alertSecondButtonReturn:
            return .keepBoth
        default:
            return .cancel
        }
    }

    // MARK: NSTableViewDelegate

    func tableViewSelectionDidChange(_ notification: Notification) {
        let names = Set(tableView.selectedRowIndexes.compactMap { rows.indices.contains($0) ? rows[$0].name : nil })
        if names != model.selectedNames {
            model.selectedNames = names
        }
        loadPreviewItems()
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard let tableColumn, let column = SortKey.Column(rawValue: tableColumn.identifier.rawValue) else {
            return nil
        }
        let entry = rows[row]
        let cell = reusableCell(for: column)
        switch column {
        case .name:
            cell.textField?.stringValue = entry.name
            cell.imageView?.image = icon(for: entry)
        case .size:
            cell.textField?.stringValue = entry.isDir ? "" : formatSize(bytes: entry.size)
        case .modified:
            cell.textField?.stringValue = entry.modified.map {
                Self.dateFormatter.string(from: Date(timeIntervalSince1970: TimeInterval($0)))
            } ?? ""
        case .permissions:
            cell.textField?.stringValue = entry.permissions ?? ""
        }
        return cell
    }

    private func reusableCell(for column: SortKey.Column) -> NSTableCellView {
        let identifier = NSUserInterfaceItemIdentifier("cell-\(column.rawValue)")
        if let cell = tableView.makeView(withIdentifier: identifier, owner: self) as? NSTableCellView {
            return cell
        }
        let cell = NSTableCellView()
        cell.identifier = identifier
        let text = NSTextField(labelWithString: "")
        text.lineBreakMode = .byTruncatingTail
        text.translatesAutoresizingMaskIntoConstraints = false
        if column != .name {
            text.font = .monospacedDigitSystemFont(ofSize: NSFont.systemFontSize, weight: .regular)
            text.textColor = .secondaryLabelColor
        }
        if column == .size {
            text.alignment = .right
        }
        cell.addSubview(text)
        cell.textField = text

        var constraints = [
            text.trailingAnchor.constraint(equalTo: cell.trailingAnchor, constant: -4),
            text.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
        ]
        if column == .name {
            let image = NSImageView()
            image.translatesAutoresizingMaskIntoConstraints = false
            cell.addSubview(image)
            cell.imageView = image
            constraints += [
                image.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4),
                image.centerYAnchor.constraint(equalTo: cell.centerYAnchor),
                image.widthAnchor.constraint(equalToConstant: 16),
                image.heightAnchor.constraint(equalToConstant: 16),
                text.leadingAnchor.constraint(equalTo: image.trailingAnchor, constant: 6),
            ]
        } else {
            constraints.append(text.leadingAnchor.constraint(equalTo: cell.leadingAnchor, constant: 4))
        }
        NSLayoutConstraint.activate(constraints)
        return cell
    }

    /// Icon by type (folder or file extension), cached per extension.
    private func icon(for entry: FfiEntry) -> NSImage {
        let key = entry.isDir ? "/" : (entry.name as NSString).pathExtension.lowercased()
        if let cached = icons[key] {
            return cached
        }
        let type: UTType = entry.isDir ? .folder : (UTType(filenameExtension: key) ?? .data)
        let image = NSWorkspace.shared.icon(for: type)
        icons[key] = image
        return image
    }
}
