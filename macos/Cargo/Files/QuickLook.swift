// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import Quartz

/// Remote files downloaded for Quick Look; removed when Cargo quits.
enum PreviewCache {
    static let directory = FileManager.default.temporaryDirectory
        .appendingPathComponent("cargo-preview", isDirectory: true)

    /// `directory/<uuid>/name`, with the folder created.
    static func newLocation(named name: String) throws -> URL {
        let folder = directory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return folder.appendingPathComponent(name)
    }

    /// Delete one preview, with its folder if it is one of `newLocation`.
    static func remove(_ url: URL) {
        let folder = url.deletingLastPathComponent()
        if folder.deletingLastPathComponent().standardizedFileURL.path == directory.standardizedFileURL.path {
            try? FileManager.default.removeItem(at: folder)
        } else {
            try? FileManager.default.removeItem(at: url)
        }
    }

    static func removeAll() {
        try? FileManager.default.removeItem(at: directory)
    }
}

/// Space shows the selected rows in the Quick Look panel. The controller
/// takes the panel over while its table is in the responder chain.
extension FileTableController: @preconcurrency QLPreviewPanelDataSource, @preconcurrency QLPreviewPanelDelegate {
    /// Space: open the panel, or close it if it is open.
    func toggleQuickLook() {
        if QLPreviewPanel.sharedPreviewPanelExists(), let panel = QLPreviewPanel.shared(), panel.isVisible {
            panel.orderOut(nil)
        } else {
            QLPreviewPanel.shared()?.makeKeyAndOrderFront(nil)
        }
    }

    // The panel calls these on the main thread; they are declared on
    // NSObject without isolation.
    override func acceptsPreviewPanelControl(_ panel: QLPreviewPanel!) -> Bool {
        true
    }

    override func beginPreviewPanelControl(_ panel: QLPreviewPanel!) {
        MainActor.assumeIsolated {
            panel.dataSource = self
            panel.delegate = self
            controlsPreview = true
            loadPreviewItems()
        }
    }

    override func endPreviewPanelControl(_ panel: QLPreviewPanel!) {
        MainActor.assumeIsolated {
            controlsPreview = false
            previewGeneration += 1
            previewTask?.cancel()
            previewTask = nil
            previewItems = []
            panel.dataSource = nil
            panel.delegate = nil
        }
    }

    /// Items of the current selection, in table order; called again when
    /// the selection changes while the panel is ours. The previous
    /// selection's downloads stop.
    func loadPreviewItems() {
        guard controlsPreview else { return }
        previewGeneration += 1
        previewTask?.cancel()
        let generation = previewGeneration
        let entries = selectedRows
        let model = model
        previewTask = Task { [weak self] in
            let urls = await model.previewURLs(for: entries) {
                guard let self else { return false }
                return generation == self.previewGeneration && self.controlsPreview
            }
            guard let self, generation == previewGeneration, controlsPreview else { return }
            previewItems = urls
            QLPreviewPanel.shared()?.reloadData()
        }
    }

    func numberOfPreviewItems(in panel: QLPreviewPanel!) -> Int {
        previewItems.count
    }

    func previewPanel(_ panel: QLPreviewPanel!, previewItemAt index: Int) -> (any QLPreviewItem)! {
        previewItems.indices.contains(index) ? previewItems[index] as NSURL : nil
    }

    /// Up and down in the panel move the selection in the table.
    func previewPanel(_ panel: QLPreviewPanel!, handle event: NSEvent!) -> Bool {
        guard let event, event.type == .keyDown,
              event.specialKey == .upArrow || event.specialKey == .downArrow else { return false }
        tableView.keyDown(with: event)
        return true
    }
}
