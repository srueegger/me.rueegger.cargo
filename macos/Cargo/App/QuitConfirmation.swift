// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

/// What quitting now would lose.
struct QuitQuestion: Equatable {
    /// Running transfers would be cancelled.
    var transfersRunning: Bool
    /// Edited files whose changes are not on the server.
    var unsentFiles: [String]
}

/// Asks before quitting with running transfers or unsent changes of edited
/// files (nothing is uploaded on the way out). `applicationShouldTerminate`
/// returns `.terminateLater` at once and the answer replies later, so the
/// run loop (and the transfers' main-actor updates) keeps going meanwhile.
@MainActor
final class QuitConfirmation {
    /// Shows the question; the callback gets `true` for Quit.
    typealias Ask = @MainActor (QuitQuestion, @escaping @MainActor (Bool) -> Void) -> Void

    private let ask: Ask
    private let reply: @MainActor (Bool) -> Void
    private var asking = false

    init(
        ask: @escaping Ask = QuitConfirmation.askInWindow,
        reply: @escaping @MainActor (Bool) -> Void = { NSApp.reply(toApplicationShouldTerminate: $0) }
    ) {
        self.ask = ask
        self.reply = reply
    }

    func shouldTerminate(transfersRunning: Bool, unsentFiles: [String]) -> NSApplication.TerminateReply {
        guard transfersRunning || !unsentFiles.isEmpty else { return .terminateNow }
        if !asking {
            asking = true
            ask(QuitQuestion(transfersRunning: transfersRunning, unsentFiles: unsentFiles)) { [weak self] quit in
                guard let self else { return }
                self.asking = false
                self.reply(quit)
            }
        }
        return .terminateLater
    }

    /// Cancel is the default button: Return keeps the transfers running and
    /// the changes. Unsent changes name their files and make the button
    /// "Discard and Quit".
    static func makeAlert(_ question: QuitQuestion) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = question.transfersRunning
            ? String(localized: "Quit Cargo while transfers are running?")
            : String(localized: "Changes Not Uploaded")
        var text: [String] = []
        if question.transfersRunning {
            text.append(String(localized: "The running transfers will be cancelled."))
        }
        if !question.unsentFiles.isEmpty {
            let files = question.unsentFiles.joined(separator: ", ")
            text.append(String(localized: "Changes to these files were not uploaded and will be lost: \(files)"))
        }
        alert.informativeText = text.joined(separator: " ")
        // NSAlert gives a button titled Cancel the Escape key instead
        alert.addButton(withTitle: String(localized: "Cancel")).keyEquivalent = "\r"
        let quit = alert.addButton(withTitle: question.unsentFiles.isEmpty
            ? String(localized: "Quit")
            : String(localized: "Discard and Quit"))
        quit.hasDestructiveAction = true
        return alert
    }

    /// As a sheet on the main window; as a separate alert without one.
    static func askInWindow(_ question: QuitQuestion, _ done: @escaping @MainActor (Bool) -> Void) {
        let alert = makeAlert(question)
        let window = NSApp.mainWindow ?? NSApp.windows.first { $0.isVisible && $0.canBecomeMain }
        guard let window else {
            // Out of the delegate call, so it does not block the reply path
            DispatchQueue.main.async {
                done(alert.runModal() == .alertSecondButtonReturn)
            }
            return
        }
        window.makeKeyAndOrderFront(nil)
        alert.beginSheetModal(for: window) { response in
            done(response == .alertSecondButtonReturn)
        }
    }
}
