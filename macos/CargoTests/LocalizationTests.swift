// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class LocalizationTests: XCTestCase {
    func testGermanStringsExist() throws {
        let path = try XCTUnwrap(Bundle.main.path(forResource: "de", ofType: "lproj"))
        let bundle = try XCTUnwrap(Bundle(path: path))
        let keys = [
            "Connect", "Disconnect", "File already exists", "Transfer Complete",
            "No Saved Connections", "Keyboard Shortcuts", "Replace", "Keep Both",
            "Open in Finder", "Quit Cargo while transfers are running?", "Save Password", "Close",
            "New Folder", "Create", "Folder created", "Create folder failed: %@", "About Cargo", "Source Code", "Quick Look", "Space",
            "Pause All", "Resume All", "Paused", "Cancelled: %@", "%@ left", "Source: %@ · Destination: %@",
            "Unknown Server", "Server Key Has Changed", "Trust", "Trust New Key", "Server key not confirmed",
        ]
        for key in keys {
            let value = bundle.localizedString(forKey: key, value: nil, table: nil)
            XCTAssertNotEqual(value, key, "missing German translation for \(key)")
        }
        XCTAssertEqual(bundle.localizedString(forKey: "Connect", value: nil, table: nil), "Verbinden")
    }

    func testGermanPlurals() throws {
        let path = try XCTUnwrap(Bundle.main.path(forResource: "de", ofType: "lproj"))
        let bundle = try XCTUnwrap(Bundle(path: path))
        let de = Locale(identifier: "de")
        let items = bundle.localizedString(forKey: "%lld items", value: nil, table: nil)
        XCTAssertEqual(String(format: items, locale: de, 1), "1 Element")
        XCTAssertEqual(String(format: items, locale: de, 2), "2 Elemente")
        let del = bundle.localizedString(forKey: "Delete %lld items?", value: nil, table: nil)
        XCTAssertEqual(String(format: del, locale: de, 1), "1 Element löschen?")
        XCTAssertEqual(String(format: del, locale: de, 2), "2 Elemente löschen?")
    }
}
