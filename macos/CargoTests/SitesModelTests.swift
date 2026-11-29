// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import XCTest
@testable import Cargo

final class SitesModelTests: XCTestCase {
    private let service = "me.rueegger.cargo.tests"
    private var directory: URL!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("cargo-sites-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        setenv("CARGO_SITES_PATH", directory.appendingPathComponent("sites.json").path, 1)
    }

    override func tearDownWithError() throws {
        unsetenv("CARGO_SITES_PATH")
        try? FileManager.default.removeItem(at: directory)
    }

    private func makeSite() -> FfiSite {
        var site = newSite()
        site.name = "Test Server"
        site.protocol = .ftp
        site.host = "example.test"
        site.port = 2121
        site.username = "tester"
        site.auth = .keyFile(path: "/tmp/id_test")
        site.remoteDir = "/srv"
        site.syncBrowsing = true
        return site
    }

    @MainActor
    func testSaveAndReloadKeepsSite() throws {
        let model = SitesModel(keychainService: service)
        XCTAssertTrue(model.sites.isEmpty)

        var site = makeSite()
        try model.save(site)
        XCTAssertEqual(model.sites, [site])

        // Saving an existing id replaces it instead of adding another
        site.name = "Renamed"
        try model.save(site)

        let reloaded = SitesModel(keychainService: service)
        XCTAssertEqual(reloaded.sites, [site])
    }

    @MainActor
    func testDeleteRemovesSiteAndPassword() throws {
        let skipKeychain = ProcessInfo.processInfo.environment["CARGO_SKIP_KEYCHAIN_TESTS"] == "1"
        let model = SitesModel(keychainService: service)
        let site = makeSite()
        let other = makeSite()
        try model.save(site)
        try model.save(other)
        if !skipKeychain {
            try Keychain.setPassword("secret", for: site.id, service: service)
        }

        try model.delete(id: site.id)

        XCTAssertEqual(model.sites, [other])
        XCTAssertEqual(SitesModel(keychainService: service).sites, [other])
        if !skipKeychain {
            XCTAssertNil(Keychain.password(for: site.id, service: service))
        }
    }
}
