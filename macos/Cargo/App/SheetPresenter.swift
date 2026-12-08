// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

/// A sheet on the main window.
enum MainSheet: Identifiable {
    case hostKey(HostKeyRequest)
    case conflict(ConflictRequest)
    case edit(EditQuestion)
    case password(FfiSite)
    case siteManager(SiteManagerRequest)

    var id: String {
        switch self {
        case .hostKey(let request): "host-key-\(request.id)"
        case .conflict(let request): "conflict-\(request.id)"
        case .edit(let question): "edit-\(question.id)"
        case .password(let site): "password-\(site.id)"
        case .siteManager(let request): "site-manager-\(request.id)"
        }
    }
}

/// Presents the main window's sheets one after the other.
///
/// SwiftUI on macOS shows one sheet at a time, and a sheet asked for while
/// another one is up or still animating away can be dropped. A host key
/// question comes right after the password sheet or the Site Manager closed
/// (fast handshake) and could get lost that way; the core would then refuse
/// the key after its timeout. So everything goes through one `.sheet`: the
/// next waiting request is presented only when no sheet is up and the last
/// one has finished going away (`didDismiss`). Host key questions come
/// first, then conflicts, then the questions of edited files, then the
/// user's own sheets.
@MainActor
@Observable
final class SheetPresenter {
    /// The sheet that is up.
    private(set) var presented: MainSheet?
    /// A sheet is going away; nothing else is presented until it is gone.
    private(set) var isDismissing = false
    /// Counts dismissals, so a late fallback of an earlier one does nothing.
    @ObservationIgnored private var dismissal = 0
    /// How long to wait for `didDismiss` before presenting anyway.
    @ObservationIgnored private let dismissTimeout: Duration

    init(dismissTimeout: Duration = .seconds(1)) {
        self.dismissTimeout = dismissTimeout
    }

    /// The request to show next, by priority.
    static func next(in model: AppModel) -> MainSheet? {
        if let question = model.hostKeys.questions.first {
            return .hostKey(question)
        }
        if let conflict = model.transfers.conflicts.first {
            return .conflict(conflict)
        }
        if let question = model.edits.questions.first {
            return .edit(question)
        }
        if let site = model.passwordPrompt {
            return .password(site)
        }
        if let request = model.siteManager {
            return .siteManager(request)
        }
        return nil
    }

    /// Whether `sheet` still waits for the user.
    static func isWaiting(_ sheet: MainSheet, in model: AppModel) -> Bool {
        switch sheet {
        case .hostKey(let request):
            model.hostKeys.questions.contains { $0.id == request.id }
        case .conflict(let request):
            model.transfers.conflicts.contains { $0.id == request.id }
        case .edit(let question):
            model.edits.questions.contains { $0.id == question.id }
        case .password(let site):
            model.passwordPrompt?.id == site.id
        case .siteManager(let request):
            model.siteManager?.id == request.id
        }
    }

    /// The requests changed: close a sheet that has its answer (a button,
    /// or the core stopped waiting), or present the next one if the window
    /// is free.
    func refresh(_ model: AppModel) {
        if let presented {
            if !Self.isWaiting(presented, in: model) {
                close(model)
            }
            return
        }
        guard !isDismissing else { return }
        presented = Self.next(in: model)
    }

    /// The sheet went away without an answer (its own `dismiss()`, or the
    /// system): a host key is not trusted, an edit question means "Don't
    /// Upload" or "Cancel", a password or Site Manager request is done. A
    /// conflict stays and comes back.
    func userDismissed(_ model: AppModel) {
        guard let presented else { return }
        switch presented {
        case .hostKey(let request):
            model.hostKeys.dismissed(request.id)
        case .conflict:
            break
        case .edit(let question):
            model.edits.dismissed(question.id)
        case .password(let site):
            if model.passwordPrompt?.id == site.id {
                model.passwordPrompt = nil
            }
        case .siteManager(let request):
            if model.siteManager?.id == request.id {
                model.siteManager = nil
            }
        }
        close(model)
    }

    /// SwiftUI reports the sheet gone (`onDismiss`): present the next one.
    func didDismiss(_ model: AppModel) {
        guard isDismissing else { return }
        isDismissing = false
        refresh(model)
    }

    private func close(_ model: AppModel) {
        guard presented != nil else { return }
        presented = nil
        isDismissing = true
        dismissal += 1
        // Should `onDismiss` never come, the next sheet still gets its turn
        let this = dismissal
        let timeout = dismissTimeout
        Task { [weak self, weak model] in
            try? await Task.sleep(for: timeout)
            guard let self, let model, self.dismissal == this else { return }
            self.didDismiss(model)
        }
    }
}
