// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

/// Context menu of a file list, as in `src/window/context_menus.rs`:
/// Upload or Download, Rename, Delete, Permissions, New Folder, Refresh.
extension FileTableController {
    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        // Right-clicking a row outside the selection selects it first
        let clicked = tableView.clickedRow
        if clicked >= 0, !tableView.selectedRowIndexes.contains(clicked) {
            tableView.selectRowIndexes([clicked], byExtendingSelection: false)
        }
        let selection = selectedRows
        let hasOperations = model.operations != nil

        if !selection.isEmpty, model.onTransferSelected != nil {
            let title = model.side == .local ? String(localized: "Upload") : String(localized: "Download")
            let item = menu.addItem(withTitle: title, action: #selector(transferSelection), keyEquivalent: "")
            item.target = self
            item.isEnabled = model.canTransferSelected?() ?? false
            menu.addItem(.separator())
        }
        if !selection.isEmpty {
            let rename = menu.addItem(withTitle: String(localized: "Rename"), action: #selector(renameSelection), keyEquivalent: "")
            rename.target = self
            rename.isEnabled = selection.count == 1 && hasOperations
            let delete = menu.addItem(withTitle: String(localized: "Delete"), action: #selector(deleteSelection), keyEquivalent: "")
            delete.target = self
            delete.isEnabled = hasOperations
            let permissions = menu.addItem(withTitle: String(localized: "Permissions"), action: #selector(changePermissions), keyEquivalent: "")
            permissions.target = self
            permissions.isEnabled = hasOperations
            menu.addItem(.separator())
        }
        let folder = menu.addItem(withTitle: String(localized: "New Folder"), action: #selector(newFolder), keyEquivalent: "")
        folder.target = self
        folder.isEnabled = hasOperations
        let refresh = menu.addItem(withTitle: String(localized: "Refresh"), action: #selector(refreshList), keyEquivalent: "")
        refresh.target = self
    }

    @objc private func transferSelection() {
        model.onTransferSelected?()
    }

    @objc private func refreshList() {
        let model = model
        Task { await model.reload() }
    }

    @objc private func newFolder() {
        let model = model
        let window = view.window
        Task {
            guard let name = await OperationDialogs.newFolder(in: window) else { return }
            await model.makeFolder(named: name)
        }
    }

    @objc private func renameSelection() {
        guard let entry = selectedRows.first, selectedRows.count == 1 else { return }
        let model = model
        let window = view.window
        Task {
            guard let name = await OperationDialogs.rename(entry.name, in: window) else { return }
            await model.rename(entry, to: name)
        }
    }

    @objc private func deleteSelection() {
        let entries = selectedRows
        guard !entries.isEmpty else { return }
        let model = model
        let window = view.window
        Task {
            guard await OperationDialogs.confirmDelete(entries.map(\.name), in: window) else { return }
            await model.delete(entries)
        }
    }

    @objc private func changePermissions() {
        let entries = selectedRows
        guard let first = entries.first else { return }
        let model = model
        let window = view.window
        // Several entries start from the first one's permissions
        let name = entries.count == 1 ? first.name : String(localized: "\(entries.count) items")
        Task {
            guard let result = await OperationDialogs.permissions(
                name: name,
                current: first.permissions ?? "",
                isDir: entries.contains(where: \.isDir),
                in: window
            ) else { return }
            await model.setPermissions(entries, mode: result.mode, recursive: result.recursive)
        }
    }
}
