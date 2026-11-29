// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// Menu commands and their keyboard shortcuts. Toolbar buttons call the same
/// actions but carry no shortcuts of their own.
struct CargoCommands: Commands {
    let model: AppModel
    @AppStorage("showHiddenFiles") private var showHidden = false
    @AppStorage("showSidebar") private var showSidebar = true
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(replacing: .appInfo) {
            Button("About Cargo") {
                AboutPanel.show()
            }
        }
        CommandGroup(replacing: .help) {
            Button("Keyboard Shortcuts") {
                openWindow(id: "shortcuts")
            }
            .keyboardShortcut("?", modifiers: .command)
        }
        CommandGroup(replacing: .newItem) {}
        CommandGroup(replacing: .saveItem) {
            Button("Site Manager") {
                model.siteManager = SiteManagerRequest(selectedSiteID: nil)
            }
            .keyboardShortcut("s")
            Divider()
            Button("Upload Selected Files") {
                model.browser.upload()
            }
            .keyboardShortcut("u")
            .disabled(!model.browser.canUpload)
            Button("Download Selected Files") {
                model.browser.download()
            }
            .keyboardShortcut("d")
            .disabled(!model.browser.canDownload)
        }
        CommandGroup(before: .toolbar) {
            Button("Refresh") {
                Task { await model.browser.reload() }
            }
            .keyboardShortcut("r")
            Toggle("Show Hidden Files", isOn: $showHidden)
                .keyboardShortcut(".", modifiers: [.command, .shift])
            Divider()
        }
        CommandGroup(replacing: .sidebar) {
            Button("Toggle Sidebar") {
                showSidebar.toggle()
            }
            .keyboardShortcut("s", modifiers: [.command, .control])
        }
    }
}
