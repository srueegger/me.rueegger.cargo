// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Security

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

    /// The stored password, or `nil` if there is none or access is denied.
    static func password(for siteID: String, service: String = defaultService) -> String? {
        var query = baseQuery(siteID, service)
        query[kSecReturnData as String] = true
        query[kSecMatchLimit as String] = kSecMatchLimitOne

        var result: CFTypeRef?
        guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data
        else { return nil }
        return String(data: data, encoding: .utf8)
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
