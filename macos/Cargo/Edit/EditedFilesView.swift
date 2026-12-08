// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// "Edited Files" above the queue: one row per edit session with its file,
/// server and state, "Upload" for unsent changes and "Close". A section of
/// its own, so "Clear completed transfers" never takes sessions away.
struct EditedFilesView: View {
    let model: EditSessionsModel

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Edited Files")
                    .font(.headline)
                Spacer()
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            List(model.sessions, id: \.id) { info in
                EditedFileRow(info: info, model: model)
            }
            .listStyle(.plain)
            // Up to three rows, then it scrolls
            .frame(height: CGFloat(min(model.sessions.count, 3)) * 28 + 4)
            Divider()
        }
    }
}

struct EditedFileRow: View {
    let info: FfiEditSessionInfo
    let model: EditSessionsModel

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "pencil")
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            Text(verbatim: info.filename)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(width: 180, alignment: .leading)
                .help(info.remotePath)
            Text(verbatim: info.siteKey)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            Spacer()
            Text(EditSessionsModel.stateLabel(info.state))
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.tail)
                .frame(maxWidth: 220, alignment: .trailing)
                .help(EditSessionsModel.stateLabel(info.state))
            if EditSessionsModel.canUpload(info.state) {
                Button("Upload") { model.upload(info.id) }
                    .controlSize(.small)
            }
            Button("Close") {
                Task { await model.close(info.id) }
            }
            .controlSize(.small)
        }
        .padding(.vertical, 2)
    }
}

/// The questions of the edit sessions, in the window's one sheet host.
/// The safe answer is the default: Return never uploads over a foreign
/// change nor discards changes.
struct EditQuestionSheet: View {
    let question: EditQuestion
    let onAnswer: (EditReply) -> Void

    @State private var dontAskAgain = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 28))
                    .foregroundStyle(isWarning ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 6) {
                    content
                }
            }
            HStack {
                Spacer()
                buttons
            }
        }
        .padding(20)
        .frame(width: 440)
    }

    private var icon: String {
        switch question.kind {
        case .upload: "arrow.up.doc"
        case .overwrite, .unsent: "exclamationmark.triangle.fill"
        }
    }

    private var isWarning: Bool {
        if case .upload = question.kind { return false }
        return true
    }

    @ViewBuilder
    private var content: some View {
        switch question.kind {
        case .upload(let name):
            Text("“\(name)” was changed")
                .font(.headline)
            Text("Upload the change to the server?")
                .fixedSize(horizontal: false, vertical: true)
            Toggle("Don't ask again for this file", isOn: $dontAskAgain)
        case .overwrite(let name):
            Text("“\(name)” was changed on the server")
                .font(.headline)
            Text("Someone changed the file on the server since you opened it. Upload your change anyway and overwrite theirs?")
                .fixedSize(horizontal: false, vertical: true)
        case .unsent(let names, _):
            Text("Changes Not Uploaded")
                .font(.headline)
            Text("Changes to these files were not uploaded: \(names.joined(separator: ", "))")
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    @ViewBuilder
    private var buttons: some View {
        switch question.kind {
        case .upload:
            Button("Don't Upload") { onAnswer(.cancel) }
                .keyboardShortcut(.cancelAction)
            Button("Upload") { onAnswer(.upload(dontAskAgain: dontAskAgain)) }
                .keyboardShortcut(.defaultAction)
        case .overwrite:
            Button("Overwrite", role: .destructive) { onAnswer(.overwrite) }
            Button("Don't Upload") { onAnswer(.cancel) }
                .keyboardShortcut(.defaultAction)
                // A button has one shortcut: an invisible twin takes Escape
                .background {
                    Button("Don't Upload") { onAnswer(.cancel) }
                        .keyboardShortcut(.cancelAction)
                        .opacity(0)
                        .accessibilityHidden(true)
                }
        case .unsent(_, let canUpload):
            Button("Cancel", role: .cancel) { onAnswer(.cancel) }
                .keyboardShortcut(.cancelAction)
            Button("Discard", role: .destructive) { onAnswer(.discard) }
            if canUpload {
                Button("Upload") { onAnswer(.upload(dontAskAgain: false)) }
                    .keyboardShortcut(.defaultAction)
            }
        }
    }
}
