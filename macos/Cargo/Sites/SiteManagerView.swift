// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import SwiftUI

/// Site list with an edit form. Changes are saved as they are made (like
/// Linux); the password goes to the keychain when leaving the site.
struct SiteManagerView: View {
    @Bindable var model: AppModel
    let request: SiteManagerRequest

    @Environment(\.dismiss) private var dismiss
    @State private var selectedID: String?
    /// Edited copy of the selected site.
    @State private var draft: FfiSite?
    @State private var password = ""
    /// What `password` was loaded from, so leaving the site writes only a
    /// real change.
    @State private var passwordState = SitePasswordState()
    @State private var savePassword = true
    /// Remembered while switching the authentication method.
    @State private var keyFilePath = ""
    @State private var errorMessage: String?

    private var sites: SitesModel { model.sites }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                siteList
                    .frame(width: 210)
                Divider()
                if let site = Binding($draft) {
                    SiteForm(
                        site: site,
                        password: $password,
                        savePassword: $savePassword,
                        keyFilePath: $keyFilePath
                    )
                } else {
                    ContentUnavailableView {
                        Label("Select a Site", systemImage: "server.rack")
                    } description: {
                        Text("Select a site from the list or create a new one")
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            Divider()
            HStack {
                Spacer()
                Button("Close") { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Connect", action: connect)
                    .keyboardShortcut(.defaultAction)
                    .disabled(draft == nil)
            }
            .padding(12)
        }
        .frame(width: 780, height: 580)
        .onAppear {
            if request.createsSite {
                addSite()
            } else {
                selectedID = request.selectedSiteID
                load(request.selectedSiteID)
            }
        }
        .onChange(of: selectedID) { old, new in
            if let old { storePassword(for: old) }
            load(new)
        }
        .onChange(of: draft) { _, new in
            guard let new, new != sites.site(id: new.id) else { return }
            perform { try sites.save(new) }
        }
        .onDisappear {
            if let selectedID { storePassword(for: selectedID) }
        }
        .alert(
            errorMessage ?? "",
            isPresented: Binding(
                get: { errorMessage != nil },
                set: { if !$0 { errorMessage = nil } }
            )
        ) {
            Button("OK") {}
        }
    }

    private var siteList: some View {
        VStack(spacing: 0) {
            List(selection: $selectedID) {
                ForEach(sites.sites) { site in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(site.name)
                        if !site.host.isEmpty {
                            Text(verbatim: "\(site.host):\(site.port)")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .tag(site.id)
                }
            }
            .overlay {
                if sites.sites.isEmpty {
                    Text("No saved sites")
                        .foregroundStyle(.secondary)
                }
            }
            Divider()
            HStack(spacing: 0) {
                Button(action: addSite) {
                    Image(systemName: "plus").frame(width: 24, height: 20)
                }
                .help("New Site")
                Button(action: deleteSelected) {
                    Image(systemName: "minus").frame(width: 24, height: 20)
                }
                .help("Delete Site")
                // Like the sidebar's menu: not the active connection
                .disabled(selectedID == nil || selectedID == model.connectedSiteID)
                Spacer()
            }
            .buttonStyle(.borderless)
            .padding(4)
        }
    }

    private func load(_ id: String?) {
        draft = id.flatMap { sites.site(id: $0) }
        password = passwordState.load(id.map { sites.lookupPassword(for: $0) } ?? .missing)
        savePassword = true
        if case .keyFile(let path) = draft?.auth {
            keyFilePath = path
        } else {
            keyFilePath = ""
        }
    }

    /// Keychain follows the form: the entered password when "Save Password"
    /// is on, nothing otherwise.
    private func storePassword(for id: String) {
        guard let site = sites.site(id: id) else { return } // deleted
        let wanted: String? = if savePassword, site.auth != .agent, !password.isEmpty {
            password
        } else {
            nil
        }
        guard let update = passwordState.update(wanted: wanted) else { return }
        perform {
            switch update {
            case .store(let password): try sites.setPassword(password, for: id)
            case .remove: try sites.setPassword(nil, for: id)
            }
            passwordState.didWrite(update)
        }
    }

    private func addSite() {
        var site = newSite()
        site.name = String(localized: "New Site")
        perform {
            try sites.save(site)
            selectedID = site.id
        }
    }

    private func deleteSelected() {
        guard let id = selectedID, id != model.connectedSiteID else { return }
        // Clear the selection first so the old password is not stored again
        draft = nil
        perform { try sites.delete(id: id) }
        selectedID = nil
    }

    private func connect() {
        guard let site = draft else { return }
        let secret: String? = site.auth == .agent || password.isEmpty ? nil : password
        dismiss()
        Task { await model.connect(site, secret: secret) }
    }

    private func perform(_ action: () throws -> Void) {
        do {
            try action()
        } catch {
            errorMessage = String(localized: "Error: \(AppModel.message(for: error))")
        }
    }
}

/// The fields of `data/ui/site_manager_dialog.ui`.
private struct SiteForm: View {
    @Binding var site: FfiSite
    @Binding var password: String
    @Binding var savePassword: Bool
    @Binding var keyFilePath: String

    private enum AuthChoice: Hashable {
        case password, keyFile, agent
    }

    var body: some View {
        Form {
            Section("General") {
                TextField("Site Name", text: $site.name)
            }
            Section("Connection") {
                Picker("Protocol", selection: protocolBinding) {
                    Text(verbatim: "SFTP").tag(FfiProtocol.sftp)
                    Text(verbatim: "FTP").tag(FfiProtocol.ftp)
                    Text(verbatim: "FTPS").tag(FfiProtocol.ftps)
                }
                TextField("Host", text: $site.host)
                TextField("Port", value: portBinding, format: .number.grouping(.never))
            }
            Section("Authentication") {
                TextField("Username", text: $site.username)
                Picker("Authentication Method", selection: authBinding) {
                    Text("Password").tag(AuthChoice.password)
                    Text("Key File").tag(AuthChoice.keyFile)
                    Text("SSH Agent").tag(AuthChoice.agent)
                }
                if case .keyFile = site.auth {
                    LabeledContent("Key File") {
                        HStack {
                            if keyFilePath.isEmpty {
                                Text("No file selected")
                            } else {
                                Text(verbatim: URL(fileURLWithPath: keyFilePath).lastPathComponent)
                            }
                            Button("Browse for key file", systemImage: "folder", action: chooseKeyFile)
                                .labelStyle(.iconOnly)
                                .help("Browse for key file")
                        }
                    }
                }
                if site.auth != .agent {
                    SecureField("Password", text: $password)
                    Toggle("Save Password", isOn: $savePassword)
                }
            }
            Section("Directories") {
                LabeledContent("Local Directory") {
                    HStack {
                        Group {
                            if let dir = site.localDir {
                                Text(verbatim: dir)
                            } else {
                                Text("Default")
                            }
                        }
                        .lineLimit(1)
                        .truncationMode(.middle)
                        Button("Browse for directory", systemImage: "folder", action: chooseLocalDir)
                            .labelStyle(.iconOnly)
                            .help("Browse for directory")
                    }
                }
                TextField("Remote Directory", text: optional($site.remoteDir))
                Toggle(isOn: $site.syncBrowsing) {
                    Text("Synchronized Browsing")
                    Text("Keep both panels in sync when changing directories")
                }
            }
        }
        .formStyle(.grouped)
    }

    /// Changing the protocol resets the port to its default (21 or 22).
    private var protocolBinding: Binding<FfiProtocol> {
        Binding {
            site.protocol
        } set: { newValue in
            guard newValue != site.protocol else { return }
            site.protocol = newValue
            site.port = newValue == .sftp ? 22 : 21
        }
    }

    private var portBinding: Binding<Int> {
        Binding {
            Int(site.port)
        } set: { newValue in
            site.port = UInt16(clamping: max(1, newValue))
        }
    }

    private var authBinding: Binding<AuthChoice> {
        Binding {
            switch site.auth {
            case .password: .password
            case .keyFile: .keyFile
            case .agent: .agent
            }
        } set: { choice in
            switch choice {
            case .password: site.auth = .password
            case .keyFile: site.auth = .keyFile(path: keyFilePath)
            case .agent: site.auth = .agent
            }
        }
    }

    private func optional(_ binding: Binding<String?>) -> Binding<String> {
        Binding {
            binding.wrappedValue ?? ""
        } set: { newValue in
            binding.wrappedValue = newValue.isEmpty ? nil : newValue
        }
    }

    private func chooseKeyFile() {
        let panel = NSOpenPanel()
        panel.message = String(localized: "Select SSH Key File")
        panel.canChooseFiles = true
        panel.canChooseDirectories = false
        panel.showsHiddenFiles = true
        let ssh = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".ssh")
        if FileManager.default.fileExists(atPath: ssh.path) {
            panel.directoryURL = ssh
        }
        guard panel.runModal() == .OK, let url = panel.url else { return }
        keyFilePath = url.path
        site.auth = .keyFile(path: url.path)
    }

    private func chooseLocalDir() {
        let panel = NSOpenPanel()
        panel.message = String(localized: "Select Local Directory")
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.directoryURL = site.localDir.map { URL(fileURLWithPath: $0) }
            ?? FileManager.default.homeDirectoryForCurrentUser
        guard panel.runModal() == .OK, let url = panel.url else { return }
        site.localDir = url.path
    }
}
