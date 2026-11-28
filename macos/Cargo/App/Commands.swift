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

    var body: some Commands {
        CommandGroup(replacing: .newItem) {}
        CommandGroup(replacing: .saveItem) {
            Button("Site Manager") {
                model.siteManager = SiteManagerRequest(selectedSiteID: nil)
            }
            .keyboardShortcut("s")
        }
    }
}
