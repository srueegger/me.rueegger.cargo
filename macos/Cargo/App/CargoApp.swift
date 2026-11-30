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

    init() {
        // Before AppKit builds the menus
        HelpMenu.hideFeedbackItem()
    }

    var body: some Scene {
        Window("Cargo", id: "main") {
            MainView(model: delegate.model)
        }
        .defaultSize(width: 1200, height: 750)
        .commands {
            CargoCommands(model: delegate.model)
        }
        Window("Keyboard Shortcuts", id: "shortcuts") {
            ShortcutsWindow()
        }
        .windowResizability(.contentSize)
    }
}

/// The Help menu holds only Keyboard Shortcuts (`CargoCommands`).
enum HelpMenu {
    /// AppKit adds "Send Cargo Feedback to Apple" while `NSShowFeedbackMenu`
    /// is on; macOS seed builds turn it on in the global domain, which wins
    /// over registered defaults. The argument domain wins over that, and is
    /// not written to disk.
    static func hideFeedbackItem(_ defaults: UserDefaults = .standard) {
        var arguments = defaults.volatileDomain(forName: UserDefaults.argumentDomain)
        arguments["NSShowFeedbackMenu"] = false
        defaults.setVolatileDomain(arguments, forName: UserDefaults.argumentDomain)
    }
}

/// Owns the model, so quitting can ask about running transfers.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = AppModel()
    private let quitConfirmation = QuitConfirmation()

    func applicationDidFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        quitConfirmation.shouldTerminate(needsConfirmation: model.transfers.quitNeedsConfirmation)
    }

    func applicationWillTerminate(_ notification: Notification) {
        PreviewCache.removeAll()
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
            ConflictSheet(request: request) { answer in
                model.transfers.answerConflict(answer, id: request.id)
            }
        }
        .sheet(item: hostKey) { request in
            HostKeySheet(request: request) { trusted in
                model.hostKeys.answer(trusted, id: request.id)
            }
            .onDisappear { model.hostKeys.dismissed(request.id) }
        }
        .onAppear {
            model.transfers.canAskConflicts = true
            model.hostKeys.canAsk = true
        }
        .onDisappear {
            model.transfers.canAskConflicts = false
            model.hostKeys.canAsk = false
        }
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

    /// The oldest waiting host key question; answered by the sheet's
    /// buttons, or "no" when the sheet goes away without one.
    private var hostKey: Binding<HostKeyRequest?> {
        Binding(get: { model.hostKeys.questions.first }, set: { _ in })
    }

    private var sidebarVisibility: Binding<NavigationSplitViewVisibility> {
        Binding(
            get: { showSidebar ? .all : .detailOnly },
            set: { showSidebar = $0 != .detailOnly }
        )
    }
}
