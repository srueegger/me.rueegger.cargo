// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

@main
struct CargoApp: App {
    @State private var model = AppModel()

    var body: some Scene {
        Window("Cargo", id: "main") {
            MainView(model: model)
        }
        .defaultSize(width: 1200, height: 750)
        .commands {
            CargoCommands(model: model)
        }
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

    private var sidebarVisibility: Binding<NavigationSplitViewVisibility> {
        Binding(
            get: { showSidebar ? .all : .detailOnly },
            set: { showSidebar = $0 != .detailOnly }
        )
    }
}
