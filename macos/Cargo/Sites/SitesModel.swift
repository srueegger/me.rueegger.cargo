// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation

extension FfiSite: Identifiable {}

/// The saved sites (`sites.json` via the Rust core) and their passwords.
@MainActor
@Observable
final class SitesModel {
    var sites: [FfiSite] = []

    private let keychainService: String

    init(keychainService: String = Keychain.defaultService) {
        self.keychainService = keychainService
        reload()
    }

    func reload() {
        sites = loadSites()
    }

    func site(id: String) -> FfiSite? {
        sites.first { $0.id == id }
    }

    /// Add `site`, or replace the saved site with the same id, and write all sites.
    func save(_ site: FfiSite) throws {
        var updated = sites
        if let index = updated.firstIndex(where: { $0.id == site.id }) {
            updated[index] = site
        } else {
            updated.append(site)
        }
        try saveSites(sites: updated)
        sites = updated
    }

    /// Remove a site and its stored password.
    func delete(id: String) throws {
        let updated = sites.filter { $0.id != id }
        try saveSites(sites: updated)
        sites = updated
        Keychain.deletePassword(for: id, service: keychainService)
    }

    func password(for id: String) -> String? {
        Keychain.password(for: id, service: keychainService)
    }

    /// Store `password`, or remove the stored one when it is `nil` or empty.
    func setPassword(_ password: String?, for id: String) throws {
        if let password, !password.isEmpty {
            try Keychain.setPassword(password, for: id, service: keychainService)
        } else {
            Keychain.deletePassword(for: id, service: keychainService)
        }
    }
}
