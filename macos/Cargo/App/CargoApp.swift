// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI
import UserNotifications

@main
struct CargoApp: App {
    @NSApplicationDelegateAdaptor private var delegate: AppDelegate

    var body: some Scene {
        Window("Cargo", id: "main") {
            MainView(model: delegate.model)
        }
        .defaultSize(width: 1200, height: 750)
        .commands {
            CargoCommands(model: delegate.model)
        }
    }
}

/// Owns the model, so quitting can ask about running transfers.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = AppModel()

    func applicationDidFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard model.transfers.quitNeedsConfirmation else { return .terminateNow }
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = String(localized: "Quit Cargo while transfers are running?")
        alert.informativeText = String(localized: "The running transfers will be cancelled.")
        alert.addButton(withTitle: String(localized: "Quit"))
        alert.addButton(withTitle: String(localized: "Cancel"))
        return alert.runModal() == .alertFirstButtonReturn ? .terminateNow : .terminateCancel
    }

    /// Show the completion notification while Cargo is in front, too.
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list]
    }
}

struct MainView: View {
    @Bindable var model: AppModel
    @AppStorage("showSidebar") private var showSidebar = true

    var body: some View {
        NavigationSplitView(columnVisibility: sidebarVisibility) {
            SidebarView(model: model)
                .navigationSplitViewColumnWidth(min: 180, ideal: 220)
        } detail: {
            BrowserView(model: model)
        }
        .sheet(item: $model.siteManager) { request in
            SiteManagerView(model: model, request: request)
        }
        .sheet(item: $model.passwordPrompt) { site in
            ConnectSheet(site: site) { secret in
                Task { await model.connect(site, secret: secret) }
            }
        }
        .sheet(item: conflict) { request in
            ConflictSheet(filename: request.filename) { answer in
                model.transfers.answerConflict(answer, id: request.id)
            }
        }
        .onAppear { model.transfers.canAskConflicts = true }
        .onDisappear { model.transfers.canAskConflicts = false }
        .alert(
            model.errorMessage ?? "",
            isPresented: Binding(
                get: { model.errorMessage != nil },
                set: { if !$0 { model.errorMessage = nil } }
            )
        ) {
            Button("OK") {}
        }
    }

    /// The oldest waiting question. Only the sheet's buttons answer it, so
    /// the setter has nothing to do.
    private var conflict: Binding<ConflictRequest?> {
        Binding(get: { model.transfers.conflicts.first }, set: { _ in })
    }

    private var sidebarVisibility: Binding<NavigationSplitViewVisibility> {
        Binding(
            get: { showSidebar ? .all : .detailOnly },
            set: { showSidebar = $0 != .detailOnly }
        )
    }
}
