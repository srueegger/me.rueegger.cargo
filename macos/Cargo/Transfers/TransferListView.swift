// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// The queue below the file lists: "Edited Files" while there are any,
/// then a header with "Pause All"/"Resume All" and "Clear", then one row
/// per transfer (`transfer_revealer` in `data/ui/window.ui`).
struct TransferListView: View {
    let model: TransferQueueModel
    var edits: EditSessionsModel?

    var body: some View {
        VStack(spacing: 0) {
            if let edits, !edits.sessions.isEmpty {
                EditedFilesView(model: edits)
            }
            HStack {
                Text("Transfers")
                    .font(.headline)
                Spacer()
                switch model.headerAction {
                case .pause:
                    Button("Pause All") { model.pauseAll() }
                        .controlSize(.small)
                case .resume:
                    Button("Resume All") { model.resumeAll() }
                        .controlSize(.small)
                case .hidden:
                    EmptyView()
                }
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
                TransferRowView(row: row, model: model)
            }
            .listStyle(.plain)
            .frame(height: 150)
        }
    }
}

/// Direction arrow, name, progress bar, status text (`status_label`) and
/// the buttons the row's status offers.
struct TransferRowView: View {
    let row: TransferRow
    let model: TransferQueueModel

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
                .help(row.statusHelp ?? "")
            HStack(spacing: 2) {
                ForEach(row.actions, id: \.self) { action in
                    Button {
                        perform(action)
                    } label: {
                        Image(systemName: action.systemImage)
                            .frame(width: 18, height: 18)
                    }
                    .buttonStyle(.borderless)
                    .help(action.label)
                    .accessibilityLabel(action.label)
                }
            }
            // Room for two buttons, so the columns line up between rows
            .frame(width: 44, alignment: .trailing)
        }
        .padding(.vertical, 2)
    }

    private func perform(_ action: TransferRowAction) {
        switch action {
        case .pause: model.pause(row.id)
        case .resume: model.resume(row.id)
        case .cancel: model.cancel(row.id)
        case .retry: model.retry(row.id)
        case .remove: model.remove(row.id)
        }
    }
}
