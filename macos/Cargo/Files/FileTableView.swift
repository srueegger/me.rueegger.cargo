// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// `FileTableController` in SwiftUI. The controller observes the model
/// itself, so updates from SwiftUI have nothing to pass on.
struct FileTableView: NSViewControllerRepresentable {
    let model: FileListModel

    func makeNSViewController(context: Context) -> FileTableController {
        FileTableController(model: model)
    }

    func updateNSViewController(_ controller: FileTableController, context: Context) {}
}
