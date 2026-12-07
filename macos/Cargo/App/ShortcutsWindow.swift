// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// The keyboard shortcuts of the menus, grouped as in
/// `data/ui/shortcuts.ui`. The keys are the ones `CargoCommands` binds.
struct ShortcutsWindow: View {
    struct Group {
        let title: LocalizedStringKey
        let items: [(LocalizedStringKey, String)]
    }

    static let groups: [Group] = [
        Group(title: "General", items: [
            ("Keyboard Shortcuts", "⌘?"),
            ("Quit", "⌘Q"),
        ]),
        Group(title: "Connection", items: [
            ("Site Manager", "⌘S"),
        ]),
        Group(title: "File Browsing", items: [
            ("Refresh", "⌘R"),
            ("Toggle Hidden Files", "⇧⌘."),
            ("Toggle Sidebar", "⌃⌘S"),
            ("Go to parent directory", "⌘↑"),
            ("Quick Look", String(localized: "Space")),
            ("New Folder", "⇧⌘N"),
        ]),
        Group(title: "Transfer", items: [
            ("Upload Selected Files", "⌘U"),
            ("Download Selected Files", "⌘D"),
        ]),
    ]

    var body: some View {
        Form {
            ForEach(Array(Self.groups.enumerated()), id: \.offset) { _, group in
                Section(group.title) {
                    ForEach(Array(group.items.enumerated()), id: \.offset) { _, item in
                        LabeledContent(item.0) {
                            Text(item.1)
                                .font(.system(.body, design: .rounded))
                                .foregroundStyle(.secondary)
                        }
                    }
                }
            }
        }
        .formStyle(.grouped)
        .frame(width: 380, height: 480)
    }
}
