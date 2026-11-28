// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class SiteActivationTests: XCTestCase {
    private func site(_ auth: FfiAuthKind) -> FfiSite {
        var site = newSite()
        site.auth = auth
        return site
    }

    func testAgentConnectsWithoutSecret() {
        let agent = site(.agent)
        XCTAssertEqual(
            SiteActivation.decide(site: agent, connectedSiteID: nil, storedSecret: "unused"),
            .connect(secret: nil)
        )
    }

    func testStoredSecretConnects() {
        XCTAssertEqual(
            SiteActivation.decide(site: site(.password), connectedSiteID: nil, storedSecret: "pw"),
            .connect(secret: "pw")
        )
        XCTAssertEqual(
            SiteActivation.decide(site: site(.keyFile(path: "/k")), connectedSiteID: nil, storedSecret: "pp"),
            .connect(secret: "pp")
        )
    }

    func testMissingSecretPrompts() {
        XCTAssertEqual(
            SiteActivation.decide(site: site(.password), connectedSiteID: nil, storedSecret: nil),
            .promptForSecret
        )
        XCTAssertEqual(
            SiteActivation.decide(site: site(.keyFile(path: "/k")), connectedSiteID: "other", storedSecret: nil),
            .promptForSecret
        )
    }

    func testConnectedSiteDisconnects() {
        let connected = site(.password)
        XCTAssertEqual(
            SiteActivation.decide(site: connected, connectedSiteID: connected.id, storedSecret: "pw"),
            .disconnect
        )
    }
}
