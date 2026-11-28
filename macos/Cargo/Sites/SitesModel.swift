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

    /// Like `password(for:)`, telling a missing password from a failed read.
    func lookupPassword(for id: String) -> KeychainLookup {
        Keychain.lookup(id, service: keychainService)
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

/// What leaving a site in the site manager writes to the keychain.
enum PasswordUpdate: Equatable {
    case store(String)
    case remove

    /// Compared with what was loaded for the form, not with a new read: if
    /// that read failed, the form was empty, and an empty form must not
    /// delete a password that may well exist. `nil`: write nothing.
    static func decide(wanted: String?, loaded: KeychainLookup) -> PasswordUpdate? {
        switch (wanted, loaded) {
        case (let wanted?, .found(let stored)) where wanted == stored:
            return nil
        case (let wanted?, _):
            return .store(wanted)
        case (nil, .found):
            return .remove
        case (nil, .missing), (nil, .failed):
            return nil
        }
    }
}

/// The keychain side of the site manager's form: what was loaded for the
/// selected site, and what leaving it writes.
struct SitePasswordState {
    private(set) var loaded: KeychainLookup = .missing

    /// Read the password for the form; `""` if none or the read failed.
    mutating func load(_ lookup: KeychainLookup) -> String {
        loaded = lookup
        return lookup.password ?? ""
    }

    /// The write for leaving the site with `wanted` in the form, decided
    /// against what was loaded: no second read that could disagree.
    func update(wanted: String?) -> PasswordUpdate? {
        PasswordUpdate.decide(wanted: wanted, loaded: loaded)
    }

    /// After a successful write, the form matches the keychain.
    mutating func didWrite(_ update: PasswordUpdate) {
        switch update {
        case .store(let password): loaded = .found(password)
        case .remove: loaded = .missing
        }
    }
}
