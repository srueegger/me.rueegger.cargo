// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import SwiftUI

/// Two panes side by side that split the width evenly, like the Linux
/// window. A dragged divider sets a new ratio, which window resizes keep.
struct EvenSplitView<Left: View, Right: View>: NSViewControllerRepresentable {
    let left: Left
    let right: Right

    func makeNSViewController(context: Context) -> EvenSplitController {
        EvenSplitController(left: AnyView(left), right: AnyView(right))
    }

    func updateNSViewController(_ controller: EvenSplitController, context: Context) {
        controller.update(left: AnyView(left), right: AnyView(right))
    }
}

final class EvenSplitController: NSSplitViewController {
    private let leftHost: NSHostingController<AnyView>
    private let rightHost: NSHostingController<AnyView>
    /// Share of the first pane; 0.5 until the user drags the divider.
    private var ratio: CGFloat = 0.5
    /// Width the divider was last placed for.
    private var placedWidth: CGFloat = 0
    private var placing = false

    init(left: AnyView, right: AnyView) {
        leftHost = Self.host(left)
        rightHost = Self.host(right)
        super.init(nibName: nil, bundle: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) is not used")
    }

    /// The content must not push the divider, so it reports no size.
    private static func host(_ view: AnyView) -> NSHostingController<AnyView> {
        let host = NSHostingController(rootView: view)
        host.sizingOptions = []
        return host
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        splitView.isVertical = true
        splitView.dividerStyle = .thin
        for host in [leftHost, rightHost] {
            let item = NSSplitViewItem(viewController: host)
            item.minimumThickness = 320
            item.holdingPriority = .defaultLow
            addSplitViewItem(item)
        }
    }

    func update(left: AnyView, right: AnyView) {
        leftHost.rootView = left
        rightHost.rootView = right
    }

    /// Place the divider at the ratio whenever the width changes.
    override func viewDidLayout() {
        super.viewDidLayout()
        let width = splitView.bounds.width
        guard width > 0, width != placedWidth else { return }
        placedWidth = width
        placing = true
        splitView.setPosition(((width - splitView.dividerThickness) * ratio).rounded(), ofDividerAt: 0)
        placing = false
    }

    /// A move at the same width is the user's drag: remember its ratio.
    override func splitViewDidResizeSubviews(_ notification: Notification) {
        super.splitViewDidResizeSubviews(notification)
        let width = splitView.bounds.width
        guard !placing, width > 0, width == placedWidth else { return }
        let usable = width - splitView.dividerThickness
        ratio = min(max(splitView.arrangedSubviews[0].frame.width / usable, 0), 1)
    }
}
