// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

extension FfiProtocol {
    /// Template image in the asset catalog.
    var iconName: String {
        switch self {
        case .ftp: "cargo-ftp"
        case .ftps: "cargo-ftps"
        case .sftp: "cargo-sftp"
        }
    }
}

/// Saved connections. A click connects, or disconnects the active one.
struct SidebarView: View {
    @Bindable var model: AppModel
    @State private var pendingDelete: FfiSite?

    var body: some View {
        // Selection mirrors the active connection (none when disconnected),
        // as on Linux; clicks are handled per row.
        List(selection: .constant(model.connectedSiteID)) {
            ForEach(model.sites.sites) { site in
                row(site)
                    .tag(site.id)
            }
        }
        .overlay {
            if model.sites.sites.isEmpty {
                ContentUnavailableView {
                    Label("No Saved Connections", systemImage: "server.rack")
                } description: {
                    Text("Add a server with the + button")
                }
            }
        }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            HStack {
                Button {
                    model.siteManager = SiteManagerRequest(createsSite: true)
                } label: {
                    Image(systemName: "plus")
                        .frame(width: 24, height: 20)
                }
                .buttonStyle(.borderless)
                .help("New Site")
                .accessibilityLabel("New Site")
                Spacer()
            }
            .padding(8)
        }
        .alert(
            "Delete Connection",
            isPresented: Binding(
                get: { pendingDelete != nil },
                set: { if !$0 { pendingDelete = nil } }
            ),
            presenting: pendingDelete
        ) { site in
            Button("Cancel", role: .cancel) {}
            Button("Delete", role: .destructive) { delete(site) }
        } message: { site in
            Text("Are you sure you want to delete '\(site.name)'?")
        }
    }

    private func row(_ site: FfiSite) -> some View {
        let isConnected = model.connectedSiteID == site.id
        return HStack {
            Label {
                Text(site.name)
            } icon: {
                Image(site.protocol.iconName)
            }
            Spacer()
            if isConnected {
                Image(systemName: "circle.fill")
                    .font(.system(size: 7))
                    .foregroundStyle(.green)
                    .help("Connected")
            }
        }
        .contentShape(Rectangle())
        .help(Text(verbatim: "\(site.username)@\(site.host)"))
        .onTapGesture {
            Task { await model.activate(site) }
        }
        .contextMenu {
            // Disconnect only for the active connection, Edit and Delete
            // only for the others
            Button("Disconnect") {
                Task { await model.disconnect() }
            }
            .disabled(!isConnected)
            Divider()
            Button("Edit") {
                model.siteManager = SiteManagerRequest(selectedSiteID: site.id)
            }
            .disabled(isConnected)
            Button("Delete") { pendingDelete = site }
                .disabled(isConnected)
        }
    }

    private func delete(_ site: FfiSite) {
        do {
            try model.sites.delete(id: site.id)
        } catch {
            model.errorMessage = String(localized: "Error: \(AppModel.message(for: error))")
        }
    }
}
