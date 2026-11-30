// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Observation
import SwiftUI

/// An SFTP server key Cargo does not know, or one that differs from the
/// stored one; answered by `HostKeySheet`.
struct HostKeyRequest: Identifiable {
    let id: UUID
    let host: String
    let port: UInt16
    let keyType: String
    let fingerprint: String
    /// The server had another key before.
    let changed: Bool
    fileprivate let reply: CheckedContinuation<Bool, Never>

    /// The host, with the port unless it is the default one.
    var server: String {
        port == 22 ? host : "\(host):\(port)"
    }
}

/// Waiting host key questions (`src/dialogs/host_key_dialog.rs`).
///
/// Fails closed, and every question gets exactly one answer: the first of
/// a button, the sheet going away, the core no longer waiting (its 120 s
/// timeout cancels the call) or the window closing wins; later ones find
/// the question gone and do nothing.
@MainActor
@Observable
final class HostKeyModel {
    /// Oldest first; the sheet shows the first.
    private(set) var questions: [HostKeyRequest] = []
    /// A window is there to ask in; without one no key is trusted.
    var canAsk = false {
        didSet {
            if !canAsk {
                for question in questions {
                    answer(false, id: question.id)
                }
            }
        }
    }

    /// Ask the user; `true` trusts the key.
    func ask(host: String, port: UInt16, keyType: String, fingerprint: String, changed: Bool) async -> Bool {
        guard canAsk else { return false }
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { reply in
                questions.append(HostKeyRequest(
                    id: id, host: host, port: port, keyType: keyType, fingerprint: fingerprint,
                    changed: changed, reply: reply
                ))
            }
        } onCancel: {
            // Runs on any thread; the answer hops to the main actor. If the
            // call was cancelled before it began, the hop still comes after
            // the question was added, which happens without suspending.
            Task { @MainActor in self.answer(false, id: id) }
        }
    }

    /// Answer question `id`; nothing happens if it has an answer already.
    func answer(_ trusted: Bool, id: UUID) {
        guard let index = questions.firstIndex(where: { $0.id == id }) else { return }
        questions.remove(at: index).reply.resume(returning: trusted)
    }

    /// The sheet of question `id` went away: if no button answered, the
    /// key is not trusted.
    func dismissed(_ id: UUID) {
        answer(false, id: id)
    }
}

/// `FfiHostKeyVerifier` for the core: the question hops to the main actor.
final class HostKeyBridge: FfiHostKeyVerifier, Sendable {
    private let model: HostKeyModel

    init(model: HostKeyModel) {
        self.model = model
    }

    func verify(host: String, port: UInt16, keyType: String, fingerprint: String, changed: Bool) async -> Bool {
        await model.ask(host: host, port: port, keyType: keyType, fingerprint: fingerprint, changed: changed)
    }
}

/// Unknown or changed server key: server, key type and fingerprint, Cancel
/// and Trust. Return and Escape cancel, so a Return left over from the
/// connect flow never trusts a key unread.
struct HostKeySheet: View {
    let request: HostKeyRequest
    let onAnswer: (Bool) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: request.changed ? "exclamationmark.triangle.fill" : "lock.shield")
                    .font(.system(size: 28))
                    .foregroundStyle(request.changed ? AnyShapeStyle(.orange) : AnyShapeStyle(.secondary))
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 6) {
                    Text(request.changed ? "Server Key Has Changed" : "Unknown Server")
                        .font(.headline)
                    Text(request.changed
                         ? "Someone could be intercepting the connection. Only trust the new key if you know that the server was set up again."
                         : "Cargo has not connected to this server before. Trust it only if the fingerprint matches the one of your server.")
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 12, verticalSpacing: 6) {
                detail("Server", request.server)
                detail("Key type", request.keyType)
                detail("Fingerprint", request.fingerprint)
            }
            .padding(.leading, 40)
            HStack {
                Spacer()
                Button(request.changed ? "Trust New Key" : "Trust", role: request.changed ? .destructive : nil) {
                    onAnswer(true)
                }
                Button("Cancel") { onAnswer(false) }
                    .keyboardShortcut(.defaultAction)
                    // A button has one shortcut: an invisible twin behind
                    // Cancel takes Escape, without taking room in the row
                    .background {
                        Button("Cancel") { onAnswer(false) }
                            .keyboardShortcut(.cancelAction)
                            .opacity(0)
                            .accessibilityHidden(true)
                    }
            }
        }
        .padding(20)
        .frame(width: 460)
    }

    private func detail(_ name: LocalizedStringKey, _ value: String) -> some View {
        GridRow {
            Text(name)
                .foregroundStyle(.secondary)
                .gridColumnAlignment(.trailing)
            Text(verbatim: value)
                .font(.body.monospaced())
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}
