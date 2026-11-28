// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

extension NSPasteboard.PasteboardType {
    /// Entries dragged out of a Cargo file list (Linux: `DndPayload`).
    static let cargoEntry = NSPasteboard.PasteboardType("me.rueegger.cargo.entry")
}

/// Entries of one list folder, as JSON on the pasteboard. The table writes
/// one item per dragged row; `read(from:)` joins them again.
struct EntryDrag: Codable, Equatable {
    var side: Side
    /// Folder of the source list.
    var path: String
    var names: [String]
    var isDir: [Bool]

    var selection: [FfiSelection] {
        zip(names, isDir).map { FfiSelection(name: $0, isDir: $1) }
    }

    func pasteboardItem() -> NSPasteboardItem {
        let item = NSPasteboardItem()
        if let data = try? JSONEncoder().encode(self) {
            item.setData(data, forType: .cargoEntry)
        }
        return item
    }

    /// All dragged entries, or `nil` if the drag holds none of ours (or
    /// mixes lists or folders).
    static func read(from pasteboard: NSPasteboard) -> EntryDrag? {
        let parts = (pasteboard.pasteboardItems ?? []).compactMap { item -> EntryDrag? in
            guard let data = item.data(forType: .cargoEntry) else { return nil }
            return try? JSONDecoder().decode(EntryDrag.self, from: data)
        }
        guard var joined = parts.first else { return nil }
        for part in parts.dropFirst() {
            guard part.side == joined.side, part.path == joined.path else { return nil }
            joined.names += part.names
            joined.isDir += part.isDir
        }
        return joined
    }
}
