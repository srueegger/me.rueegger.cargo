// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// Local list left, remote list right, with the window toolbar
/// (`data/ui/window.ui`).
struct BrowserView: View {
    let model: AppModel
    @AppStorage("showHiddenFiles") private var showHidden = false
    @AppStorage("syncNavigation") private var syncNavigation = false

    private var browser: BrowserModel { model.browser }

    /// The queue, or edited files above it.
    private var showsTransfers: Bool {
        model.transfers.isRevealed || !model.edits.sessions.isEmpty
    }

    var body: some View {
        VStack(spacing: 0) {
            EvenSplitView(
                left: FilePanelView(model: browser.local),
                right: RemotePane(model: model)
            )
            if showsTransfers {
                Divider()
                TransferListView(model: model.transfers, edits: model.edits)
                    .transition(.move(edge: .bottom))
            }
        }
        .animation(.default, value: showsTransfers)
        .toolbar {
            ToolbarItemGroup {
                Button {
                    browser.upload()
                } label: {
                    Label("Upload", systemImage: "arrow.up.doc")
                }
                .help("Upload selected files")
                .disabled(!browser.canUpload)

                Button {
                    browser.download()
                } label: {
                    Label("Download", systemImage: "arrow.down.doc")
                }
                .help("Download selected files")
                .disabled(!browser.canDownload)
            }
            ToolbarItemGroup {
                Toggle(isOn: $showHidden) {
                    Label("Show Hidden Files", systemImage: "eye")
                }
                .help("Show Hidden Files")

                Toggle(isOn: $syncNavigation) {
                    Label("Synchronized Browsing", systemImage: "link")
                }
                .help("Synchronized Browsing")

                Button {
                    Task { await browser.reload() }
                } label: {
                    Label("Refresh", systemImage: "arrow.clockwise")
                }
                .help("Refresh")
            }
        }
        .task {
            browser.syncNavigation = syncNavigation
            if showHidden {
                await browser.setShowHidden(true)
            } else {
                await browser.local.reload()
            }
        }
        .onChange(of: showHidden) { _, show in
            Task { await browser.setShowHidden(show) }
        }
        .onChange(of: syncNavigation) { _, sync in
            browser.syncNavigation = sync
        }
        .onChange(of: model.connectedSiteID) { _, id in
            // A site with synchronized browsing turns it on, as on Linux
            if let id, model.sites.site(id: id)?.syncBrowsing == true {
                syncNavigation = true
            }
        }
    }
}

/// The remote list while connected, otherwise a placeholder.
struct RemotePane: View {
    let model: AppModel

    var body: some View {
        if let remote = model.browser.remote {
            FilePanelView(model: remote)
                .id(ObjectIdentifier(remote))
        } else if model.isConnecting {
            ProgressView("Connecting…")
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ContentUnavailableView("Not connected to a server", systemImage: "network.slash")
        }
    }
}

/// Path field with the up button, the table and the status line
/// (`data/ui/file_panel.ui`).
struct FilePanelView: View {
    let model: FileListModel
    @State private var pathText = ""

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 4) {
                Button {
                    Task { await model.up() }
                } label: {
                    Image(systemName: "chevron.up")
                }
                .help("Go to parent directory")
                .accessibilityLabel("Go to parent directory")
                .disabled(FileListModel.parent(of: model.path) == nil)

                TextField("Enter path...", text: $pathText)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(submitPath)
            }
            .padding(6)
            Divider()
            FileTableView(model: model)
            Divider()
            Text(model.status)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 6)
                .padding(.vertical, 3)
        }
        .onChange(of: model.path, initial: true) { _, path in
            pathText = path
        }
    }

    /// Local paths that are no folder are ignored, as on Linux.
    private func submitPath() {
        let target = pathText
        if model.side == .local {
            guard BrowserModel.isDirectory(target) else {
                pathText = model.path
                return
            }
        }
        Task { await model.navigate(to: target) }
    }
}
