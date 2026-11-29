// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class InfoPlistTests: XCTestCase {
    /// Without it macOS denies connections to hosts on the local network.
    func testLocalNetworkUsageDescriptionPresent() {
        let text = Bundle.main.object(forInfoDictionaryKey: "NSLocalNetworkUsageDescription") as? String
        XCTAssertFalse(text?.isEmpty ?? true)
    }

    func testLocalNetworkUsageDescriptionGerman() throws {
        let path = try XCTUnwrap(Bundle.main.path(forResource: "de", ofType: "lproj"))
        let bundle = try XCTUnwrap(Bundle(path: path))
        XCTAssertEqual(
            bundle.localizedString(forKey: "NSLocalNetworkUsageDescription", value: nil, table: "InfoPlist"),
            "Cargo verbindet sich mit FTP- und SFTP-Servern in Ihrem lokalen Netzwerk."
        )
    }
}
