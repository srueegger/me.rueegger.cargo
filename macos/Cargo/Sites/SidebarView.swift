// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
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

/// What an event that changed the sidebar selection does.
enum SidebarSelectionEffect: Equatable {
    /// Only select (keyboard navigation, the context menu's click).
    case select
    /// Activate the row; the click's tap must not activate it again.
    case activateMouse
    /// Activate the row (accessibility selection and the like).
    case activate

    static func of(_ type: NSEvent.EventType?, modifiers: NSEvent.ModifierFlags = []) -> Self {
        if opensContextMenu(type, modifiers: modifiers) {
            return .select
        }
        switch type {
        case .keyDown:
            return .select
        case .leftMouseDown, .leftMouseUp:
            return .activateMouse
        default:
            return .activate
        }
    }

    /// A right click or Control-click opens the context menu and must never
    /// connect, switch or disconnect.
    static func opensContextMenu(_ type: NSEvent.EventType?, modifiers: NSEvent.ModifierFlags) -> Bool {
        switch type {
        case .rightMouseDown, .rightMouseUp:
            return true
        case .leftMouseDown, .leftMouseUp:
            return modifiers.contains(.control)
        default:
            return false
        }
    }
}

/// Saved connections. Activating a row (click, Return, accessibility
/// selection or press) connects, or disconnects the active one; arrow keys
/// only move the selection.
struct SidebarView: View {
    @Bindable var model: AppModel
    @State private var pendingDelete: FfiSite?
    /// Mirrors the active connection (none when disconnected), as on Linux.
    @State private var selection: String?
    /// Mouse event whose selection change already activated a row, so the
    /// row's tap for the same click is not handled twice.
    @State private var selectingMouseEvent: Int?

    var body: some View {
        List(selection: selectionBinding) {
            ForEach(model.sites.sites) { site in
                row(site)
                    .tag(site.id)
            }
        }
        .contextMenu(forSelectionType: String.self) { ids in
            if let id = ids.first, let site = model.sites.site(id: id) {
                menu(for: site)
            }
        } primaryAction: { ids in
            // Return on the selected row; double-clicks are already handled
            // as clicks
            guard NSApp.currentEvent?.type == .keyDown, let id = ids.first else { return }
            activate(id)
        }
        .onChange(of: model.connectedSiteID, initial: true) { _, id in
            selection = id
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
        // A click on the already selected row changes no selection
        .simultaneousGesture(TapGesture().onEnded {
            guard let event = NSApp.currentEvent, event.clickCount == 1,
                  event.eventNumber != selectingMouseEvent,
                  !SidebarSelectionEffect.opensContextMenu(event.type, modifiers: event.modifierFlags)
            else { return }
            activate(site.id)
        })
        .accessibilityAction { activate(site.id) }
    }

    @ViewBuilder
    private func menu(for site: FfiSite) -> some View {
        let isConnected = model.connectedSiteID == site.id
        // Disconnect only for the active connection, Edit and Delete only
        // for the others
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

    /// Clicks and accessibility selection activate; keyboard navigation
    /// (arrow keys, type-select) only selects.
    private var selectionBinding: Binding<String?> {
        Binding {
            selection
        } set: { newValue in
            selection = newValue
            guard let newValue else { return }
            let event = NSApp.currentEvent
            switch SidebarSelectionEffect.of(event?.type, modifiers: event?.modifierFlags ?? []) {
            case .select:
                return
            case .activateMouse:
                selectingMouseEvent = event?.eventNumber
            case .activate:
                break
            }
            activate(newValue)
        }
    }

    private func activate(_ id: String) {
        guard let site = model.sites.site(id: id) else { return }
        Task {
            await model.activate(site)
            // A failed or cancelled attempt keeps showing the active site
            selection = model.connectedSiteID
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
