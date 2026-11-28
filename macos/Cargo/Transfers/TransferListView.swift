// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// The queue below the file lists: header with "Clear", then one row per
/// transfer (`transfer_revealer` in `data/ui/window.ui`).
struct TransferListView: View {
    let model: TransferQueueModel

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Transfers")
                    .font(.headline)
                Spacer()
                Button {
                    model.clearCompleted()
                } label: {
                    Image(systemName: "clear")
                }
                .buttonStyle(.borderless)
                .help("Clear completed transfers")
                .accessibilityLabel("Clear completed transfers")
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            List(model.items) { row in
                TransferRowView(row: row)
            }
            .listStyle(.plain)
            .frame(height: 150)
        }
    }
}

/// Direction arrow, name, progress bar and status text (`status_label`).
struct TransferRowView: View {
    let row: TransferRow

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: row.direction == .upload ? "arrow.up" : "arrow.down")
                .foregroundStyle(.secondary)
                .accessibilityLabel(row.direction == .upload ? "Upload" : "Download")
            Text(row.filename)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(width: 180, alignment: .leading)
            ProgressView(value: row.progress)
                .progressViewStyle(.linear)
            Text(row.statusLabel)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.tail)
                .frame(width: 200, alignment: .trailing)
        }
        .padding(.vertical, 2)
    }
}
