// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import Foundation
import Observation
import UserNotifications

/// One transfer in the list, like `TransferItem` in `src/transfer/item.rs`.
/// A class, so a progress update redraws only its own row.
@MainActor
@Observable
final class TransferRow: Identifiable {
    let id: UInt64
    let filename: String
    let direction: FfiDirection
    /// The core queue (connection) the row belongs to.
    let tag: UInt64
    var status: FfiStatus = .queued
    /// 0…1
    var progress: Double = 0
    var bytes: UInt64 = 0
    /// 0 while unknown.
    var total: UInt64 = 0
    /// 0 while unknown (the first second of a start, or not running).
    var bytesPerSecond: UInt64 = 0
    var error: String?
    /// The row belongs to a closed connection: it can be cancelled but not
    /// paused, since going on would connect again to a server the user left.
    var detached = false

    init(id: UInt64, filename: String, direction: FfiDirection, tag: UInt64 = 0) {
        self.id = id
        self.filename = filename
        self.direction = direction
        self.tag = tag
    }

    /// Same texts as `status_label` on Linux; speed and remaining time with
    /// the system formatters.
    var statusLabel: String {
        switch status {
        case .queued:
            return String(localized: "Queued")
        case .active:
            guard bytesPerSecond > 0 else { return sizeLabel }
            let speed = "\(ByteCountFormatter.string(fromByteCount: Int64(clamping: bytesPerSecond), countStyle: .file))/s"
            guard total > 0 else { return speed }
            let left = total > bytes ? total - bytes : 0
            return "\(speed) · \(Self.formatRemaining(left / bytesPerSecond))"
        case .completed:
            return String(localized: "Completed")
        case .failed:
            if let error, !error.isEmpty {
                return String(localized: "Failed: \(error)")
            }
            return String(localized: "Failed")
        case .skipped:
            return String(localized: "Skipped")
        case .paused:
            return String(localized: "Paused")
        case .cancelled:
            if let error, !error.isEmpty {
                return String(localized: "Cancelled: \(error)")
            }
            return String(localized: "Cancelled")
        }
    }

    /// Percentage and sizes, e.g. "42% (1.0 MB / 2.4 MB)".
    var sizeLabel: String {
        let percent = Int(progress * 100)
        let transferred = formatSize(bytes: bytes)
        if total > 0 {
            return "\(percent)% (\(transferred) / \(formatSize(bytes: total)))"
        }
        return "\(percent)% (\(transferred))"
    }

    /// Tooltip of the status text, which is cut off in the row: the sizes
    /// while running or paused, the whole error otherwise.
    var statusHelp: String? {
        switch status {
        case .active, .paused:
            return sizeLabel
        case .failed, .cancelled:
            return error.flatMap { $0.isEmpty ? nil : $0 }
        case .queued, .completed, .skipped:
            return nil
        }
    }

    /// The buttons the row offers, in this order.
    var actions: [TransferRowAction] {
        TransferRowAction.allCases.filter { $0.applies(to: status) && !(detached && $0 == .pause) }
    }

    /// The text of a status's error from the core: its own messages pass
    /// on, its notes are replaced by ours (as `error_text` on Linux).
    nonisolated static func errorText(_ error: String?) -> String? {
        if error == overwrittenFileRemovedNote() {
            return String(localized: "The existing file was overwritten and has been removed.")
        }
        // An edited file changed on the server: the edit sessions ask
        if error == remoteChangedNote() {
            return nil
        }
        return error
    }

    /// "3m 5s left": at most two units, abbreviated.
    static func formatRemaining(_ seconds: UInt64, locale: Locale = .current) -> String {
        let formatter = DateComponentsFormatter()
        formatter.unitsStyle = .abbreviated
        formatter.maximumUnitCount = 2
        formatter.allowedUnits = [.day, .hour, .minute, .second]
        var calendar = Calendar.current
        calendar.locale = locale
        formatter.calendar = calendar
        let duration = formatter.string(from: TimeInterval(seconds)) ?? ""
        return String(localized: "\(duration) left")
    }
}

/// A button at the end of a queue row (`RowAction` on Linux).
enum TransferRowAction: CaseIterable {
    case pause, resume, cancel, retry, remove

    var systemImage: String {
        switch self {
        case .pause: "pause.fill"
        case .resume: "play.fill"
        case .cancel: "xmark.circle"
        case .retry: "arrow.clockwise"
        case .remove: "trash"
        }
    }

    var label: String {
        switch self {
        case .pause: String(localized: "Pause")
        case .resume: String(localized: "Resume")
        case .cancel: String(localized: "Cancel")
        case .retry: String(localized: "Retry")
        case .remove: String(localized: "Remove")
        }
    }

    /// Whether the button is offered for a row with `status`.
    func applies(to status: FfiStatus) -> Bool {
        switch self {
        case .pause: status == .queued || status == .active
        case .resume: status == .paused
        case .cancel: status == .queued || status == .active || status == .paused
        case .retry: status == .failed || status == .cancelled
        case .remove: status == .failed || status == .cancelled || status == .completed || status == .skipped
        }
    }
}

/// What the "Pause All"/"Resume All" button in the queue header does.
enum QueueHeaderAction: Equatable {
    case pause, resume, hidden

    /// Pause while anything waits or runs, else resume what is paused.
    static func of(_ statuses: [FfiStatus]) -> Self {
        if statuses.contains(where: { $0 == .queued || $0 == .active }) {
            return .pause
        }
        return statuses.contains(.paused) ? .resume : .hidden
    }
}

/// A destination that exists; answered by `ConflictSheet`.
struct ConflictRequest: Identifiable {
    let id = UUID()
    let filename: String
    let sourceSize: UInt64
    /// `nil`: unknown.
    let destSize: UInt64?
    fileprivate let reply: CheckedContinuation<FfiConflictAnswer?, Never>

    /// "Resume" is offered only for a destination smaller than the source.
    var canResume: Bool {
        destSize.map { $0 < sourceSize } ?? false
    }
}

/// How the items of `enqueueFrontAndWait` ended.
enum QueueOutcome: Equatable, Sendable {
    case completed
    /// The first failure's message.
    case failed(String)
    /// The connection is no longer the current one; nothing was queued.
    case notQueued
}

/// What a core queue reports, tagged with the queue it came from.
enum QueueEvent: Sendable {
    case added(id: UInt64, request: FfiTransferRequest)
    case status(id: UInt64, status: FfiStatus, error: String?)
    case progress(id: UInt64, bytes: UInt64, total: UInt64?, bytesPerSecond: UInt64?)
    case removed(id: UInt64)
    case drained(FfiSummary)
}

/// The rows of all core queues (one per connection), like
/// `GtkTransferQueue` in `src/transfer/queue.rs`. Queues of earlier
/// connections keep reporting until their round ends.
@MainActor
@Observable
final class TransferQueueModel {
    typealias Tag = UInt64

    private(set) var items: [TransferRow] = []
    /// Something waits or runs in some queue (paused rows do not count).
    private(set) var isRunning = false
    /// Waiting questions, oldest first; the sheet shows the first.
    private(set) var conflicts: [ConflictRequest] = []
    /// The list below the file lists is shown (Linux: `transfer_revealer`).
    var isRevealed = false
    /// A window is there to ask in; without one conflicts are skipped.
    var canAskConflicts = false {
        didSet {
            if !canAskConflicts {
                while !conflicts.isEmpty {
                    answerConflict(nil)
                }
            }
        }
    }

    /// A transfer stopped: reload its destination list.
    @ObservationIgnored var onReload: ((FfiDirection) -> Void)?
    /// A detached queue is done with its connection: once nothing in it
    /// waits or runs (Linux: the last reference to the connection drops).
    @ObservationIgnored var onRelease: ((FfiConnection) -> Void)?
    /// The edit sessions that use each new connection's queue. A detached
    /// queue they still need stays (with its connection) until they let go.
    @ObservationIgnored var edits: EditSessionsModel? {
        didSet {
            edits?.onSessionsChanged = { [weak self] in self?.settleDetached() }
        }
    }

    private struct Core {
        let queue: FfiTransferQueue
        let connection: FfiConnection
    }

    /// Queue of the current connection.
    @ObservationIgnored private var current: (tag: Tag, core: Core)?
    /// Tag of `current`, observed for the header button.
    private var currentTag: Tag?
    /// Queues with rows or work, including those of closed connections.
    @ObservationIgnored private var cores: [Tag: Core] = [:]
    /// Detached queues whose connection `onRelease` got already.
    @ObservationIgnored private var released: Set<Tag> = []
    /// One activity per queue while something in it waits or runs (Linux:
    /// application hold).
    @ObservationIgnored private var activities: [Tag: any NSObjectProtocol] = [:]
    @ObservationIgnored private var rowsByID: [UInt64: TransferRow] = [:]
    @ObservationIgnored private var nextTag: Tag = 1
    /// Callers of `enqueueFrontAndWait` waiting for their items.
    @ObservationIgnored private var waiters: [Waiter] = []
    @ObservationIgnored private let notifier: @MainActor (FfiSummary) -> Void

    init(notifier: @escaping @MainActor (FfiSummary) -> Void = TransferNotifier.post) {
        self.notifier = notifier
    }

    /// Quitting now would cancel transfers. Paused ones do not count.
    var quitNeedsConfirmation: Bool {
        // The core knows right after `enqueue`, before its events arrive
        cores.values.contains { $0.queue.isRunning() }
    }

    /// The header button, for the current connection's rows only.
    var headerAction: QueueHeaderAction {
        guard let currentTag else { return .hidden }
        return .of(items.filter { $0.tag == currentTag }.map(\.status))
    }

    /// Start a core queue for a new connection.
    func attach(_ connection: FfiConnection) {
        detach()
        let tag = nextTag
        nextTag += 1
        let bridge = QueueBridge(tag: tag, model: self)
        let core = Core(
            queue: FfiTransferQueue(connection: connection, observer: bridge, resolver: bridge, edits: edits?.core),
            connection: connection
        )
        cores[tag] = core
        current = (tag, core)
        currentTag = tag
        edits?.attach(core.queue, siteKey: connection.hostLabel())
    }

    /// Stop using the current queue (disconnect or switch). Paused, failed
    /// and cancelled rows go; their partial files stay. Waiting and running
    /// transfers go on until the round ends; the connection is released then.
    /// The edit sessions are detached first, so a paused upload of theirs
    /// keeps its changes as "Disconnected".
    func detach() {
        guard let (tag, core) = current else { return }
        edits?.detach()
        current = nil
        currentTag = nil
        discardInactive(of: core)
        for row in items where row.tag == tag {
            row.detached = true
        }
        settle(tag)
    }

    /// Queue `requests` if `connection` is still the current one; they were
    /// expanded against it. Returns false (nothing queued) otherwise.
    func enqueue(_ requests: [FfiTransferRequest], for connection: FfiConnection) -> Bool {
        guard !requests.isEmpty, let core = currentCore(for: connection) else { return false }
        _ = core.queue.enqueue(requests: requests)
        isRevealed = true
        return true
    }

    /// Like `enqueue`, but before the waiting items; returns the new ids
    /// (none if `connection` is no longer the current one).
    func enqueueFront(_ requests: [FfiTransferRequest], for connection: FfiConnection) -> [UInt64] {
        guard !requests.isEmpty, let core = currentCore(for: connection) else { return [] }
        let ids = core.queue.enqueueFront(requests: requests)
        isRevealed = true
        return ids
    }

    /// `enqueueFront`, then wait until every new item is finished (a Finder
    /// drop completes only then). The core reports a final status for every
    /// item; skipped counts as finished, too. (Not the drained event: one
    /// of the previous round may still be on its way.)
    func enqueueFrontAndWait(_ requests: [FfiTransferRequest], for connection: FfiConnection) async -> QueueOutcome {
        guard !requests.isEmpty else { return .completed }
        let ids = enqueueFront(requests, for: connection)
        guard !ids.isEmpty else { return .notQueued }
        // Registered before suspending: the items' events hop to the main
        // actor after this, so none is missed
        return await withCheckedContinuation { reply in
            waiters.append(Waiter(pending: Set(ids), reply: reply))
        }
    }

    // MARK: Row and header buttons

    /// Pause a waiting or running transfer; its partial file stays.
    @discardableResult
    func pause(_ id: UInt64) -> Bool {
        withCore(of: id) { $0.queue.pause(id: id) }
    }

    /// Queue a paused transfer again; it goes on from its partial file.
    @discardableResult
    func resume(_ id: UInt64) -> Bool {
        withCore(of: id) { $0.queue.resume(id: id) }
    }

    /// Cancel a waiting, running or paused transfer; its partial file goes.
    @discardableResult
    func cancel(_ id: UInt64) -> Bool {
        withCore(of: id) { $0.queue.cancel(id: id) }
    }

    /// Queue a failed or cancelled transfer again.
    @discardableResult
    func retry(_ id: UInt64) -> Bool {
        withCore(of: id) { $0.queue.retry(id: id) }
    }

    /// Take a finished transfer off the list.
    @discardableResult
    func remove(_ id: UInt64) -> Bool {
        guard let tag = rowsByID[id]?.tag, withCore(of: id, { $0.queue.remove(id: id) }) else { return false }
        removeRows([id])
        settle(tag)
        return true
    }

    /// Pause the current connection's transfers. Those of closed
    /// connections run to their end.
    func pauseAll() {
        _ = current?.core.queue.pauseAll()
    }

    func resumeAll() {
        _ = current?.core.queue.resumeAll()
    }

    /// Remove completed, skipped, failed and cancelled transfers.
    func clearCompleted() {
        for (tag, core) in cores {
            removeRows(core.queue.clearFinished())
            settle(tag)
        }
        if items.isEmpty {
            isRevealed = false
        }
    }

    /// Answer the conflict `id` (default: the first one); `nil` skips.
    func answerConflict(_ answer: FfiConflictAnswer?, id: UUID? = nil) {
        let index = id == nil ? conflicts.indices.first : conflicts.firstIndex { $0.id == id }
        guard let index else { return }
        conflicts.remove(at: index).reply.resume(returning: answer)
    }

    // MARK: Events (from `QueueBridge`)

    func askConflict(_ filename: String, sourceSize: UInt64, destSize: UInt64?) async -> FfiConflictAnswer? {
        guard canAskConflicts else { return nil }
        return await withCheckedContinuation { reply in
            conflicts.append(ConflictRequest(filename: filename, sourceSize: sourceSize, destSize: destSize, reply: reply))
        }
    }

    func handle(_ event: QueueEvent, from tag: Tag) {
        switch event {
        case .added(let id, let request):
            let row = TransferRow(id: id, filename: request.filename, direction: request.direction, tag: tag)
            row.detached = tag != currentTag
            items.append(row)
            rowsByID[id] = row
        case .status(let id, let status, let coreError):
            let error = TransferRow.errorText(coreError)
            switch status {
            case .failed:
                finishWaiting(for: id, error: error.flatMap { $0.isEmpty ? nil : $0 } ?? String(localized: "Failed"))
            case .cancelled:
                finishWaiting(for: id, error: error.flatMap { $0.isEmpty ? nil : $0 } ?? String(localized: "Cancelled"))
            case .completed, .skipped:
                finishWaiting(for: id, error: nil)
            case .queued, .active, .paused:
                break
            }
            if let row = rowsByID[id] {
                update(row, to: status, error: error)
            }
            // A row of a closed connection that stopped without finishing
            // goes, as on the disconnect itself
            if tag != currentTag, status == .paused || status == .failed || status == .cancelled,
               let core = cores[tag] {
                discardInactive(of: core)
            }
        case .progress(let id, let bytes, let total, let bytesPerSecond):
            guard let row = rowsByID[id] else { return }
            row.bytes = bytes
            row.bytesPerSecond = bytesPerSecond ?? 0
            if let total {
                row.total = total
                if total > 0 {
                    row.progress = Double(bytes) / Double(total)
                }
            }
            return
        case .removed(let id):
            removeRows([id])
        case .drained(let summary):
            notifier(summary)
            // Failed, cancelled and paused rows stay for a retry. A queue of
            // a closed connection keeps nothing: going on would connect
            // again to a server the user left.
            if let core = cores[tag] {
                removeRows(core.queue.clearSucceeded())
                if tag != currentTag {
                    discardInactive(of: core)
                }
            }
        }
        settle(tag)
    }

    private func update(_ row: TransferRow, to status: FfiStatus, error: String?) {
        row.error = error
        switch status {
        case .completed:
            row.progress = 1
        case .active:
            break
        default:
            // The next start measures its speed afresh
            row.bytesPerSecond = 0
        }
        row.status = status
        switch status {
        case .completed, .failed, .paused, .cancelled:
            onReload?(row.direction)
        case .queued, .active, .skipped:
            break
        }
    }

    /// Drop the core's paused, failed and cancelled items and their rows.
    /// A paused item waited for by `enqueueFrontAndWait` ends as cancelled.
    private func discardInactive(of core: Core) {
        let ids = core.queue.discardInactive()
        for id in ids {
            finishWaiting(for: id, error: String(localized: "Cancelled"))
        }
        removeRows(ids)
    }

    /// An edit session changed: a detached queue it held may be free now.
    private func settleDetached() {
        for tag in cores.keys where tag != currentTag {
            settle(tag)
        }
    }

    /// After an event of queue `tag`: hold the activity while something in
    /// it waits or runs; release a detached queue's connection once nothing
    /// does and the edit sessions no longer need it (an upload of theirs
    /// can come back after a question, e.g. "Overwrite"), and forget the
    /// queue once its rows are gone, too. (A stale drained event of an
    /// earlier round finds the queue running.)
    private func settle(_ tag: Tag) {
        let core = cores[tag]
        let running = core?.queue.isRunning() ?? false
        if running, activities[tag] == nil {
            activities[tag] = ProcessInfo.processInfo.beginActivity(
                options: [.userInitiated, .idleSystemSleepDisabled],
                reason: "Transferring files"
            )
        } else if !running, let activity = activities.removeValue(forKey: tag) {
            ProcessInfo.processInfo.endActivity(activity)
        }
        isRunning = !activities.isEmpty
        guard let core, tag != currentTag, !running else { return }
        if edits?.core.holdsQueue(queue: core.queue) == true {
            return
        }
        if released.insert(tag).inserted {
            onRelease?(core.connection)
        }
        if !items.contains(where: { $0.tag == tag }) {
            cores[tag] = nil
            released.remove(tag)
        }
    }

    private func finishWaiting(for id: UInt64, error: String?) {
        for index in waiters.indices.reversed() {
            guard waiters[index].pending.remove(id) != nil else { continue }
            if waiters[index].firstError == nil {
                waiters[index].firstError = error
            }
            if waiters[index].pending.isEmpty {
                let waiter = waiters.remove(at: index)
                waiter.reply.resume(returning: waiter.firstError.map(QueueOutcome.failed) ?? .completed)
            }
        }
    }

    private func currentCore(for connection: FfiConnection) -> Core? {
        guard let core = current?.core, core.connection === connection else { return nil }
        return core
    }

    /// Run `action` on the core queue that owns row `id`.
    private func withCore(of id: UInt64, _ action: (Core) -> Bool) -> Bool {
        guard let tag = rowsByID[id]?.tag, let core = cores[tag] else { return false }
        return action(core)
    }

    /// Drop the rows of `ids`. The core reports the same removals as
    /// `itemRemoved` later; those find nothing left to do.
    private func removeRows(_ ids: [UInt64]) {
        let gone = Set(ids)
        guard !gone.isEmpty else { return }
        for id in gone {
            rowsByID[id] = nil
        }
        items.removeAll { gone.contains($0.id) }
    }
}

/// Items of one `enqueueFrontAndWait` call (ids are unique across queues).
private struct Waiter {
    var pending: Set<UInt64>
    var firstError: String?
    let reply: CheckedContinuation<QueueOutcome, Never>
}

/// Observer and resolver of one core queue. The core calls in on a tokio
/// thread, partly under its lock: every method returns at once and hops to
/// the main actor.
final class QueueBridge: FfiTransferObserver, FfiConflictResolver, Sendable {
    private let tag: TransferQueueModel.Tag
    private let model: TransferQueueModel

    init(tag: TransferQueueModel.Tag, model: TransferQueueModel) {
        self.tag = tag
        self.model = model
    }

    private func send(_ event: QueueEvent) {
        let model = model, tag = tag
        Task { @MainActor in model.handle(event, from: tag) }
    }

    func itemAdded(id: UInt64, request: FfiTransferRequest) {
        send(.added(id: id, request: request))
    }

    func statusChanged(id: UInt64, status: FfiStatus, error: String?) {
        send(.status(id: id, status: status, error: error))
    }

    func progress(id: UInt64, bytesTransferred: UInt64, totalBytes: UInt64?, bytesPerSecond: UInt64?) {
        send(.progress(id: id, bytes: bytesTransferred, total: totalBytes, bytesPerSecond: bytesPerSecond))
    }

    func itemRemoved(id: UInt64) {
        send(.removed(id: id))
    }

    func queueDrained(summary: FfiSummary) {
        send(.drained(summary))
    }

    func resolve(filename: String, sourceSize: UInt64, destSize: UInt64?) async -> FfiConflictAnswer? {
        await model.askConflict(filename, sourceSize: sourceSize, destSize: destSize)
    }
}

/// The notification at the end of a round (`send_completion_notification`).
enum TransferNotifier {
    @MainActor private static var authorization: Task<Bool, Never>?

    static func body(for summary: FfiSummary) -> String? {
        let uploads = summary.uploadsCompleted
        let downloads = summary.downloadsCompleted
        let failed = summary.failed
        let completed = uploads + downloads
        if completed == 0 && failed == 0 {
            return nil
        }
        if failed > 0 && completed == 0 {
            return String(localized: "Transfer failed")
        }
        if completed == 1 && failed == 0 {
            let name = summary.lastCompleted?.filename ?? ""
            if summary.lastCompleted?.direction ?? .upload == .upload {
                return String(localized: "'\(name)' successfully uploaded")
            }
            return String(localized: "'\(name)' successfully downloaded")
        }
        if failed > 0 {
            return String(localized: "Transfer completed with \(Int(failed)) errors")
        }
        if downloads == 0 {
            return String(localized: "All files successfully uploaded")
        }
        if uploads == 0 {
            return String(localized: "All files successfully downloaded")
        }
        return String(localized: "All files successfully transferred")
    }

    /// Asks for permission on the first round; without it, nothing is shown.
    @MainActor
    static func post(_ summary: FfiSummary) {
        guard let body = body(for: summary) else { return }
        let authorization = authorization ?? Task {
            (try? await UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound])) ?? false
        }
        self.authorization = authorization
        Task {
            guard await authorization.value else { return }
            let content = UNMutableNotificationContent()
            content.title = String(localized: "Transfer Complete")
            content.body = body
            let request = UNNotificationRequest(identifier: "transfer-complete", content: content, trigger: nil)
            try? await UNUserNotificationCenter.current().add(request)
        }
    }
}
