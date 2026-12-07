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

/// Owns the model, so quitting can ask about running transfers and
/// unsent changes of edited files.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = AppModel()
    private let quitConfirmation = QuitConfirmation()

    func applicationDidFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        quitConfirmation.shouldTerminate(
            transfersRunning: model.transfers.quitNeedsConfirmation,
            unsentFiles: model.edits.unsent.map(\.filename)
        )
    }

    /// Nothing is uploaded on the way out: the edit sessions end and
    /// their cache goes, like the Quick Look one.
    func applicationWillTerminate(_ notification: Notification) {
        model.edits.discardAll()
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
    @State private var sheets = SheetPresenter()

    var body: some View {
        NavigationSplitView(columnVisibility: sidebarVisibility) {
            SidebarView(model: model)
                .navigationSplitViewColumnWidth(min: 180, ideal: 220)
        } detail: {
            BrowserView(model: model)
        }
        // One sheet host for all of them, see `SheetPresenter`
        .sheet(item: presentedSheet, onDismiss: { sheets.didDismiss(model) }) { sheet in
            switch sheet {
            case .hostKey(let request):
                HostKeySheet(request: request) { trusted in
                    model.hostKeys.answer(trusted, id: request.id)
                }
                .onDisappear { model.hostKeys.dismissed(request.id) }
            case .conflict(let request):
                ConflictSheet(request: request) { answer in
                    model.transfers.answerConflict(answer, id: request.id)
                }
            case .edit(let question):
                EditQuestionSheet(question: question) { reply in
                    model.edits.answer(reply, id: question.id)
                }
                .onDisappear { model.edits.dismissed(question.id) }
            case .password(let site):
                ConnectSheet(site: site) { secret in
                    Task { await model.connect(site, secret: secret) }
                }
            case .siteManager(let request):
                SiteManagerView(model: model, request: request)
            }
        }
        .onChange(of: waitingSheets, initial: true) {
            sheets.refresh(model)
        }
        .onAppear {
            model.transfers.canAskConflicts = true
            model.hostKeys.canAsk = true
            model.edits.canAsk = true
        }
        .onDisappear {
            model.transfers.canAskConflicts = false
            model.hostKeys.canAsk = false
            model.edits.canAsk = false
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

    /// The presented sheet; set to `nil` when a sheet closes itself.
    private var presentedSheet: Binding<MainSheet?> {
        Binding(get: { sheets.presented }, set: { if $0 == nil { sheets.userDismissed(model) } })
    }

    /// Everything that waits for a sheet; a change lets `sheets` react.
    private var waitingSheets: [String] {
        model.hostKeys.questions.map { "host-key-\($0.id)" }
            + model.transfers.conflicts.map { "conflict-\($0.id)" }
            + model.edits.questions.map { "edit-\($0.id)" }
            + [model.passwordPrompt.map { "password-\($0.id)" }, model.siteManager.map { "site-manager-\($0.id)" }].compactMap { $0 }
    }

    private var sidebarVisibility: Binding<NavigationSplitViewVisibility> {
        Binding(
            get: { showSidebar ? .all : .detailOnly },
            set: { showSidebar = $0 != .detailOnly }
        )
    }
}
