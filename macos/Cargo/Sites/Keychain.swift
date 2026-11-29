// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import OSLog
import Security

/// A keychain read: the password, none stored, or the read failed (access
/// denied, keychain locked, ...).
enum KeychainLookup: Equatable {
    case found(String)
    case missing
    case failed(OSStatus)

    var password: String? {
        if case .found(let password) = self { password } else { nil }
    }
}

/// Site passwords in the login keychain: one generic password per site,
/// the account being the site id. Passwords never go into `sites.json`.
enum Keychain {
    static let defaultService = "me.rueegger.cargo"

    struct Failure: LocalizedError {
        let status: OSStatus

        var errorDescription: String? {
            SecCopyErrorMessageString(status, nil) as String? ?? "OSStatus \(status)"
        }
    }

    private static let log = Logger(subsystem: "me.rueegger.cargo", category: "keychain")

    /// The stored password, or `nil` if there is none or access is denied.
    static func password(for siteID: String, service: String = defaultService) -> String? {
        lookup(siteID, service: service).password
    }

    /// The stored password, telling a missing item from a failed read.
    /// Failures are logged (never the password).
    static func lookup(_ siteID: String, service: String = defaultService) -> KeychainLookup {
        var query = baseQuery(siteID, service)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne

        var result: CFTypeRef?
        let status = SecItemCopyMatching(query as CFDictionary, &result)
        switch status {
        case errSecSuccess:
            guard let data = result as? Data, let password = String(data: data, encoding: .utf8) else {
                log.error("Keychain item for site \(siteID, privacy: .public) is not UTF-8 text")
                return .failed(errSecDecode)
            }
            return .found(password)
        case errSecItemNotFound:
            return .missing
        default:
            let message = Failure(status: status).errorDescription ?? ""
            log.error("Keychain read for site \(siteID, privacy: .public) failed: \(status) \(message, privacy: .public)")
            return .failed(status)
        }
    }

    /// Store or replace the password for a site.
    static func setPassword(_ password: String, for siteID: String, service: String = defaultService) throws {
        let data = Data(password.utf8)
        let query = baseQuery(siteID, service)
        let update = [kSecValueData as String: data] as CFDictionary

        var status = SecItemUpdate(query as CFDictionary, update)
        if status == errSecItemNotFound {
            var item = query
            item[kSecValueData as String] = data
            item[kSecAttrLabel as String] = "Cargo"
            status = SecItemAdd(item as CFDictionary, nil)
        }
        guard status == errSecSuccess else { throw Failure(status: status) }
    }

    /// Remove the password for a site; missing items are fine.
    static func deletePassword(for siteID: String, service: String = defaultService) {
        SecItemDelete(baseQuery(siteID, service) as CFDictionary)
    }

    private static func baseQuery(_ siteID: String, _ service: String) -> [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: siteID,
        ]
    }
}
