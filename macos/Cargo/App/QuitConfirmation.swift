// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

/// Asks before quitting with running transfers. `applicationShouldTerminate`
/// returns `.terminateLater` at once and the answer replies later, so the
/// run loop (and the transfers' main-actor updates) keeps going meanwhile.
@MainActor
final class QuitConfirmation {
    /// Shows the question; the callback gets `true` for Quit.
    typealias Ask = @MainActor (@escaping @MainActor (Bool) -> Void) -> Void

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

    func shouldTerminate(needsConfirmation: Bool) -> NSApplication.TerminateReply {
        guard needsConfirmation else { return .terminateNow }
        if !asking {
            asking = true
            ask { [weak self] quit in
                guard let self else { return }
                self.asking = false
                self.reply(quit)
            }
        }
        return .terminateLater
    }

    /// Cancel is the default button: Return keeps the transfers running.
    static func makeAlert() -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(localized: "Quit Cargo while transfers are running?")
        alert.informativeText = String(localized: "The running transfers will be cancelled.")
        // NSAlert gives a button titled Cancel the Escape key instead
        alert.addButton(withTitle: String(localized: "Cancel")).keyEquivalent = "\r"
        let quit = alert.addButton(withTitle: String(localized: "Quit"))
        quit.hasDestructiveAction = true
        return alert
    }

    /// As a sheet on the main window; as a separate alert without one.
    static func askInWindow(_ done: @escaping @MainActor (Bool) -> Void) {
        let alert = makeAlert()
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
