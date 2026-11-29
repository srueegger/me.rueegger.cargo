// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import SwiftUI
import XCTest
@testable import Cargo

/// The two file lists share the width evenly, like the Linux panes.
@MainActor
final class EvenSplitTests: XCTestCase {
    private func makeWindow(width: CGFloat) -> (NSWindow, EvenSplitController) {
        let controller = EvenSplitController(
            left: AnyView(Text("left").frame(width: 700)),
            right: AnyView(Text("right"))
        )
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: width, height: 400),
            styleMask: [.titled, .resizable],
            backing: .buffered,
            defer: false
        )
        // Closed by the test while Swift still holds it
        window.isReleasedWhenClosed = false
        window.contentViewController = controller
        window.setContentSize(NSSize(width: width, height: 400))
        window.layoutIfNeeded()
        return (window, controller)
    }

    private func widths(_ controller: EvenSplitController) -> (CGFloat, CGFloat) {
        let views = controller.splitView.arrangedSubviews
        return (views[0].frame.width, views[1].frame.width)
    }

    func testStartsEven() {
        let (window, controller) = makeWindow(width: 1000)
        let (left, right) = widths(controller)
        XCTAssertEqual(left, right, accuracy: 2)
        window.close()
    }

    func testStaysEvenOnResizeAndContentChange() {
        let (window, controller) = makeWindow(width: 1000)
        window.setContentSize(NSSize(width: 1400, height: 400))
        window.layoutIfNeeded()
        var (left, right) = widths(controller)
        XCTAssertEqual(left, right, accuracy: 2)

        controller.update(left: AnyView(Text("other")), right: AnyView(Text("wide").frame(width: 900)))
        window.layoutIfNeeded()
        (left, right) = widths(controller)
        XCTAssertEqual(left, right, accuracy: 2)
        window.close()
    }

    func testDraggedRatioIsKept() {
        let (window, controller) = makeWindow(width: 1000)
        let divider = controller.splitView.dividerThickness
        controller.splitView.setPosition((1000 - divider) * 0.4, ofDividerAt: 0)
        window.layoutIfNeeded()

        window.setContentSize(NSSize(width: 2000, height: 400))
        window.layoutIfNeeded()
        let (left, _) = widths(controller)
        XCTAssertEqual(left, (2000 - divider) * 0.4, accuracy: 3)
        window.close()
    }
}
