// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// What to do with an existing destination (`src/dialogs/overwrite_dialog.rs`):
/// the sizes of both, five choices (six with "Resume" for a destination
/// smaller than the source) and "Apply to current queue"; Cancel skips the
/// file and is not remembered.
struct ConflictSheet: View {
    let request: ConflictRequest
    let onAnswer: (FfiConflictAnswer?) -> Void

    @State private var action: FfiConflictAction = .overwrite
    @State private var applyToQueue = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("File already exists")
                .font(.headline)
            Text("The file '\(request.filename)' already exists at the destination. What would you like to do?")
                .fixedSize(horizontal: false, vertical: true)
            Text(Self.sizesLabel(source: request.sourceSize, destination: request.destSize))
                .foregroundStyle(.secondary)
            Picker("", selection: $action) {
                Text("Overwrite").tag(FfiConflictAction.overwrite)
                if request.canResume {
                    Text("Resume").tag(FfiConflictAction.resume)
                }
                Text("Overwrite if size differs").tag(FfiConflictAction.overwriteIfSizeDiffers)
                Text("Overwrite if source is newer").tag(FfiConflictAction.overwriteIfNewer)
                Text("Skip").tag(FfiConflictAction.skip)
                Text("Rename (append number)").tag(FfiConflictAction.rename)
            }
            .pickerStyle(.radioGroup)
            .labelsHidden()
            Divider()
            Toggle("Apply to current queue", isOn: $applyToQueue)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) {
                    onAnswer(nil)
                }
                .keyboardShortcut(.cancelAction)
                Button("OK") {
                    onAnswer(FfiConflictAnswer(action: action, applyToQueue: applyToQueue))
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 420)
    }

    /// "Source: 2.0 MB · Destination: 1.2 MB" (`sizes_label` on Linux).
    static func sizesLabel(source: UInt64, destination: UInt64?) -> String {
        let destination = destination.map { formatSize(bytes: $0) } ?? String(localized: "unknown")
        return String(localized: "Source: \(formatSize(bytes: source)) · Destination: \(destination)")
    }
}
