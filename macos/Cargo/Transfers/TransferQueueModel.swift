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
    var status: FfiStatus = .queued
    /// 0…1
    var progress: Double = 0
    var bytes: UInt64 = 0
    /// 0 while unknown.
    var total: UInt64 = 0
    var error: String?

    init(id: UInt64, filename: String, direction: FfiDirection) {
        self.id = id
        self.filename = filename
        self.direction = direction
    }

    /// Same texts as `status_label` on Linux.
    var statusLabel: String {
        switch status {
        case .queued:
            return String(localized: "Queued")
        case .active:
            let percent = Int(progress * 100)
            let transferred = formatSize(bytes: bytes)
            if total > 0 {
                return "\(percent)% (\(transferred) / \(formatSize(bytes: total)))"
            }
            return "\(percent)% (\(transferred))"
        case .completed:
            return String(localized: "Completed")
        case .failed:
            if let error, !error.isEmpty {
                return String(localized: "Failed: \(error)")
            }
            return String(localized: "Failed")
        case .skipped:
            return String(localized: "Skipped")
        }
    }

    var isFinished: Bool {
        status == .completed || status == .failed || status == .skipped
    }
}

/// A destination that exists; answered by `ConflictSheet`.
struct ConflictRequest: Identifiable {
    let id = UUID()
    let filename: String
    fileprivate let reply: CheckedContinuation<FfiConflictAnswer?, Never>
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
    case progress(id: UInt64, bytes: UInt64, total: UInt64?)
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
    /// Some queue has an unfinished round.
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

    /// A transfer completed or failed: reload its destination list.
    @ObservationIgnored var onReload: ((FfiDirection) -> Void)?
    /// A detached queue is done with its connection: at `detach` if it is
    /// idle, otherwise once its round ends (Linux: the last reference to
    /// the connection drops).
    @ObservationIgnored var onRelease: ((FfiConnection) -> Void)?

    private struct Core {
        let queue: FfiTransferQueue
        let connection: FfiConnection
    }

    /// Queue of the current connection.
    @ObservationIgnored private var current: (tag: Tag, core: Core)?
    /// Queues still working, including those of closed connections.
    @ObservationIgnored private var cores: [Tag: Core] = [:]
    /// One activity per queue with an active round (Linux: application hold).
    @ObservationIgnored private var activities: [Tag: any NSObjectProtocol] = [:]
    @ObservationIgnored private var rowsByID: [UInt64: TransferRow] = [:]
    @ObservationIgnored private var nextTag: Tag = 1
    /// Callers of `enqueueFrontAndWait` waiting for their items.
    @ObservationIgnored private var waiters: [Waiter] = []
    @ObservationIgnored private let notifier: @MainActor (FfiSummary) -> Void

    init(notifier: @escaping @MainActor (FfiSummary) -> Void = TransferNotifier.post) {
        self.notifier = notifier
    }

    /// Quitting now would cancel transfers.
    var quitNeedsConfirmation: Bool {
        // The core knows right after `enqueue`, before its events arrive
        isRunning || cores.values.contains { $0.queue.isRunning() }
    }

    /// Start a core queue for a new connection.
    func attach(_ connection: FfiConnection) {
        detach()
        let tag = nextTag
        nextTag += 1
        let bridge = QueueBridge(tag: tag, model: self)
        let core = Core(
            queue: FfiTransferQueue(connection: connection, observer: bridge, resolver: bridge),
            connection: connection
        )
        cores[tag] = core
        current = (tag, core)
    }

    /// Stop using the current queue. Transfers still running in it keep
    /// reporting until its round ends; its connection is released then.
    func detach() {
        guard let (tag, core) = current else { return }
        current = nil
        if !core.queue.isRunning() {
            cores[tag] = nil
            onRelease?(core.connection)
        }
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

    /// Remove completed, failed and skipped transfers from the list.
    func clearCompleted() {
        _ = current?.core.queue.clearFinished()
        removeFinishedRows()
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

    func askConflict(_ filename: String) async -> FfiConflictAnswer? {
        guard canAskConflicts else { return nil }
        return await withCheckedContinuation { reply in
            conflicts.append(ConflictRequest(filename: filename, reply: reply))
        }
    }

    func handle(_ event: QueueEvent, from tag: Tag) {
        switch event {
        case .added(let id, let request):
            let row = TransferRow(id: id, filename: request.filename, direction: request.direction)
            items.append(row)
            rowsByID[id] = row
            if activities[tag] == nil {
                activities[tag] = ProcessInfo.processInfo.beginActivity(
                    options: [.userInitiated, .idleSystemSleepDisabled],
                    reason: "Transferring files"
                )
            }
            isRunning = true
        case .status(let id, let status, let error):
            if status == .failed {
                finishWaiting(for: id, error: error.flatMap { $0.isEmpty ? nil : $0 } ?? String(localized: "Failed"))
            } else if status == .completed || status == .skipped {
                finishWaiting(for: id, error: nil)
            }
            guard let row = rowsByID[id] else { return }
            if let error {
                row.error = error
            }
            if status == .completed {
                row.progress = 1
            }
            row.status = status
            if status == .completed || status == .failed {
                onReload?(row.direction)
            }
        case .progress(let id, let bytes, let total):
            guard let row = rowsByID[id] else { return }
            row.bytes = bytes
            if let total {
                row.total = total
                if total > 0 {
                    row.progress = Double(bytes) / Double(total)
                }
            }
        case .drained(let summary):
            notifier(summary)
            _ = cores[tag]?.queue.clearFinished()
            removeFinishedRows()
            // A detached queue is done, unless this event is a stale one of
            // an earlier round and a new round runs already: that round's
            // own drained event releases it
            if current?.tag != tag, let core = cores[tag], !core.queue.isRunning() {
                cores[tag] = nil
                onRelease?(core.connection)
            }
            if let activity = activities.removeValue(forKey: tag) {
                ProcessInfo.processInfo.endActivity(activity)
            }
            isRunning = !activities.isEmpty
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

    private func removeFinishedRows() {
        let finished = items.filter(\.isFinished)
        guard !finished.isEmpty else { return }
        for row in finished {
            rowsByID[row.id] = nil
        }
        items.removeAll(where: \.isFinished)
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

    func progress(id: UInt64, bytesTransferred: UInt64, totalBytes: UInt64?) {
        send(.progress(id: id, bytes: bytesTransferred, total: totalBytes))
    }

    func queueDrained(summary: FfiSummary) {
        send(.drained(summary))
    }

    func resolve(filename: String) async -> FfiConflictAnswer? {
        await model.askConflict(filename)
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
