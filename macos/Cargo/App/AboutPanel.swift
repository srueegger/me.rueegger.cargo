// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit

/// The standard About panel with version `X.Y`, the copyright and a link
/// to the repository.
@MainActor
enum AboutPanel {
    static let repository = URL(string: "https://github.com/srueegger/me.rueegger.cargo")!

    /// `51.0` as in Cargo.toml's `51.0.0` without the patch part.
    static var version: String {
        let raw = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
        var parts = raw.split(separator: ".")
        if parts.count == 3, parts[2] == "0" {
            parts.removeLast()
        }
        return parts.joined(separator: ".")
    }

    static func show() {
        let credits = NSMutableAttributedString(
            string: String(localized: "Source Code"),
            attributes: [
                .link: repository,
                .font: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize),
            ]
        )
        let center = NSMutableParagraphStyle()
        center.alignment = .center
        credits.addAttribute(.paragraphStyle, value: center, range: NSRange(location: 0, length: credits.length))
        NSApp.orderFrontStandardAboutPanel(options: [
            .applicationVersion: version,
            // Empty: no build number in parentheses
            .version: "",
            .credits: credits,
            NSApplication.AboutPanelOptionKey(rawValue: "Copyright"): "© 2026 Samuel Rüegger",
        ])
        NSApp.activate()
    }
}
