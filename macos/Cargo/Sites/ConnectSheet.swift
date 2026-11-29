// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import SwiftUI

/// Asks for the password or key passphrase when none is stored.
struct ConnectSheet: View {
    let site: FfiSite
    let onConnect: (String?) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var secret = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Connect to \(site.name)")
                .font(.headline)
            SecureField(prompt, text: $secret)
                .frame(width: 280)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Connect") {
                    dismiss()
                    onConnect(secret.isEmpty ? nil : secret)
                }
                .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
    }

    private var prompt: LocalizedStringKey {
        if case .keyFile = site.auth {
            "Enter passphrase for key"
        } else {
            "Enter password"
        }
    }
}
