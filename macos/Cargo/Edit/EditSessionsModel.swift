// Cargo - A dual-pane file transfer application
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

import AppKit
import Observation

/// A question of the edit sessions, answered by `EditQuestionSheet`.
enum EditQuestionKind: Equatable {
    /// The file was saved with changes: upload them?
    case upload(String)
    /// The server file changed since it was opened: overwrite it?
    case overwrite(String)
    /// Closing or disconnecting leaves these files' changes unsent.
    case unsent([String])
}

/// The answer to an `EditQuestion`. `cancel` is also the answer of a
/// closed sheet: "Don't Upload" for the first two kinds.
enum EditReply: Equatable {
    case upload(dontAskAgain: Bool)
    case overwrite
    case discard
    case cancel
}

struct EditQuestion: Identifiable {
    let id: UUID
    let kind: EditQuestionKind
    fileprivate let reply: CheckedContinuation<EditReply, Never>
}

/// The edit sessions of the window: a bridge to `FfiEditSessions`, which
/// holds the rules (when to ask, when to upload, foreign changes). This
/// side opens the editor, watches the session folders and asks the
/// questions as sheets (`SheetPresenter`).
///
/// Every question gets exactly one answer: a button, the sheet going away,
/// the window closing (`canAsk`) or the core no longer waiting. The core
/// has no timeout, so an unanswered question would park its session.
@MainActor
@Observable
final class EditSessionsModel {
    /// Opens a file in the editor for its type.
    typealias Opener = @MainActor (URL) -> Void

    /// `FileManager.temporaryDirectory/Cargo-Edit`, like the Quick Look cache.
    static let defaultCacheRoot = FileManager.default.temporaryDirectory
        .appendingPathComponent("Cargo-Edit", isDirectory: true)

    /// The sessions, oldest first.
    private(set) var sessions: [FfiEditSessionInfo] = []
    /// Waiting questions, oldest first; the sheet shows the first.
    private(set) var questions: [EditQuestion] = []
    /// A window is there to ask in; without one uploads are skipped.
    var canAsk = false {
        didSet {
            if !canAsk {
                for question in questions {
                    answer(.cancel, id: question.id)
                }
            }
        }
    }

    /// A session ended because its first download failed (the error).
    @ObservationIgnored var onError: ((String) -> Void)?
    @ObservationIgnored let core: FfiEditSessions
    @ObservationIgnored private let opener: Opener
    @ObservationIgnored private let watchDelay: Duration
    @ObservationIgnored private var watchers: [UInt64: FolderWatcher] = [:]
    /// The site of the attached queue (its connection's host label).
    @ObservationIgnored private var siteKey: String?
    /// "Close" answered with "Upload": close once the upload is done.
    @ObservationIgnored private var closeAfterUpload: Set<UInt64> = []
    /// `confirmEnd` waits for its uploads to be queued.
    @ObservationIgnored private var queueWaiters: [QueueWaiter] = []

    init(
        cacheRoot: URL = EditSessionsModel.defaultCacheRoot,
        opener: @escaping Opener = { NSWorkspace.shared.open($0) },
        watchDelay: Duration = .seconds(1)
    ) {
        let bridge = EditBridge()
        core = FfiEditSessions(cacheRoot: cacheRoot.path, observer: bridge, prompter: bridge)
        self.opener = opener
        self.watchDelay = watchDelay
        bridge.model = self
    }

    // MARK: Connection

    /// New sessions use `queue` (created with `core` as its `edits`).
    func attach(_ queue: FfiTransferQueue, siteKey: String) {
        self.siteKey = siteKey
        core.attach(queue: queue, siteKey: siteKey)
    }

    /// The connection goes away: sessions without unsent changes end, the
    /// others stay as "Disconnected" (or end once their upload is done).
    func detach() {
        siteKey = nil
        core.detach()
    }

    /// Before disconnecting: if sessions of this connection have unsent
    /// changes, ask. "Upload" queues them (and returns once they are in
    /// the queue, which then keeps the connection until they are done),
    /// "Discard" ends them; `false` for "Cancel": stay connected.
    func confirmEnd() async -> Bool {
        guard let siteKey else { return true }
        let unsent = core.unsent().filter { $0.siteKey == siteKey && $0.state != .disconnected }
        guard !unsent.isEmpty else { return true }
        switch await ask(.unsent(unsent.map(\.filename))) {
        case .upload:
            await queueUploads(unsent)
            return true
        case .discard:
            for info in unsent {
                core.close(id: info.id)
            }
            return true
        case .overwrite, .cancel:
            return false
        }
    }

    // MARK: Sessions

    /// Start editing a server file (the context menu's "Edit"). The same
    /// file again opens the editor again. `nil` without a connection.
    @discardableResult
    func edit(remotePath: String) -> UInt64? {
        core.open(remotePath: remotePath)
    }

    /// The row's "Upload": like a save, without the upload question.
    func upload(_ id: UInt64) {
        core.uploadNow(id: id)
    }

    /// The row's "Close". With unsent changes or a running upload it asks
    /// first: "Upload" closes once the upload is done, "Discard" at once.
    func close(_ id: UInt64) async {
        guard let info = sessions.first(where: { $0.id == id }) else { return }
        guard Self.isUnsent(info.state) else {
            core.close(id: id)
            return
        }
        switch await ask(.unsent([info.filename])) {
        case .upload:
            closeAfterUpload.insert(id)
            if Self.canUpload(info.state) {
                core.uploadNow(id: id)
            }
        case .discard:
            closeAfterUpload.remove(id)
            core.close(id: id)
        case .overwrite, .cancel:
            break
        }
    }

    /// Sessions whose changes are not (or not yet) on the server.
    var unsent: [FfiEditSessionInfo] {
        core.unsent()
    }

    /// End every session and delete the cache, for quitting.
    func discardAll() {
        for watcher in watchers.values {
            watcher.stop()
        }
        watchers = [:]
        closeAfterUpload = []
        core.discardAll()
        sessions = []
        for waiter in queueWaiters {
            waiter.reply.resume()
        }
        queueWaiters = []
    }

    // MARK: Questions

    /// Answer question `id`; nothing happens if it has an answer already.
    func answer(_ reply: EditReply, id: UUID) {
        guard let index = questions.firstIndex(where: { $0.id == id }) else { return }
        questions.remove(at: index).reply.resume(returning: reply)
    }

    /// The sheet of question `id` went away: no button means "cancel".
    func dismissed(_ id: UUID) {
        answer(.cancel, id: id)
    }

    func askUpload(_ filename: String) async -> FfiUploadAnswer {
        if case .upload(let dontAskAgain) = await ask(.upload(filename)) {
            return .upload(dontAskAgain: dontAskAgain)
        }
        return .skip
    }

    func askOverwrite(_ filename: String) async -> Bool {
        await ask(.overwrite(filename)) == .overwrite
    }

    private func ask(_ kind: EditQuestionKind) async -> EditReply {
        guard canAsk else { return .cancel }
        let id = UUID()
        return await withTaskCancellationHandler {
            await withCheckedContinuation { reply in
                questions.append(EditQuestion(id: id, kind: kind, reply: reply))
            }
        } onCancel: {
            // Runs on any thread; the answer hops to the main actor, after
            // the question was added (that happens without suspending)
            Task { @MainActor in self.answer(.cancel, id: id) }
        }
    }

    // MARK: Events (from `EditBridge`)

    func sessionChanged(_ info: FfiEditSessionInfo) {
        if let index = sessions.firstIndex(where: { $0.id == info.id }) {
            sessions[index] = info
        } else {
            sessions.append(info)
            sessions.sort { $0.id < $1.id }
        }
        if closeAfterUpload.contains(info.id) {
            switch info.state {
            case .open:
                closeAfterUpload.remove(info.id)
                core.close(id: info.id)
            case .dirty, .failed, .disconnected:
                // Not uploaded: the changes stay, and so does the session
                closeAfterUpload.remove(info.id)
            case .opening, .uploading, .paused:
                break
            }
        }
        queued(info.id)
    }

    func sessionRemoved(_ id: UInt64, reason: String?) {
        sessions.removeAll { $0.id == id }
        watchers.removeValue(forKey: id)?.stop()
        closeAfterUpload.remove(id)
        queued(id)
        if let reason {
            onError?(reason)
        }
    }

    /// The download is done (or the file was asked for again): show it in
    /// the editor and watch its folder.
    func openFile(_ id: UInt64, localPath: String) {
        let url = URL(fileURLWithPath: localPath)
        if watchers[id] == nil {
            let core = core
            watchers[id] = FolderWatcher(
                directory: url.deletingLastPathComponent(),
                fileName: url.lastPathComponent,
                delay: watchDelay
            ) {
                core.fileChanged(id: id)
            }
        }
        opener(url)
    }

    // MARK: Queueing before a disconnect

    /// Upload the sessions that are not in the queue yet, and return once
    /// the core has dealt with each (queued it, found it unchanged, or
    /// left it unsent after a question). Their uploads go to the queue of
    /// this connection before it is detached: a queue with work keeps its
    /// connection, an idle one is released at once.
    private func queueUploads(_ infos: [FfiEditSessionInfo]) async {
        let ids = Set(infos.filter { Self.canUpload($0.state) }.map(\.id))
        guard !ids.isEmpty else { return }
        await withCheckedContinuation { reply in
            queueWaiters.append(QueueWaiter(pending: ids, reply: reply))
            for id in ids {
                core.uploadNow(id: id)
            }
            watchQueueWaiters()
        }
    }

    /// An event of session `id` answers the waiters for it: the core sends
    /// exactly one when a save round of a `Dirty` or `Failed` session ends.
    private func queued(_ id: UInt64) {
        for index in queueWaiters.indices.reversed() {
            queueWaiters[index].pending.remove(id)
            if queueWaiters[index].pending.isEmpty {
                queueWaiters.remove(at: index).reply.resume()
            }
        }
    }

    /// Fallback: a round that ends without an event (the local copy could
    /// not be read) must not hold the disconnect for ever. Waiting while a
    /// question is open does not count.
    private func watchQueueWaiters() {
        Task { [weak self] in
            var quiet = Duration.zero
            while quiet < .seconds(5) {
                try? await Task.sleep(for: .milliseconds(250))
                guard let self, !self.queueWaiters.isEmpty else { return }
                quiet = self.questions.isEmpty ? quiet + .milliseconds(250) : .zero
            }
            guard let self else { return }
            for waiter in self.queueWaiters {
                waiter.reply.resume()
            }
            self.queueWaiters = []
        }
    }

    // MARK: Row texts

    /// Changes that are not (or not yet) on the server, as `unsent()`.
    static func isUnsent(_ state: FfiEditState) -> Bool {
        switch state {
        case .dirty, .failed, .disconnected, .uploading, .paused: true
        case .opening, .open: false
        }
    }

    /// The row offers "Upload": unsent changes of a connected site.
    static func canUpload(_ state: FfiEditState) -> Bool {
        switch state {
        case .dirty, .failed: true
        case .opening, .open, .uploading, .paused, .disconnected: false
        }
    }

    static func stateLabel(_ state: FfiEditState) -> String {
        switch state {
        case .opening:
            String(localized: "Opening")
        case .open:
            String(localized: "edit.state.open", defaultValue: "Open")
        case .uploading:
            String(localized: "Uploading")
        case .paused:
            String(localized: "edit.state.paused", defaultValue: "Paused")
        case .dirty:
            String(localized: "Changes not uploaded")
        case .failed(let error):
            String(localized: "Failed: \(error)")
        case .disconnected:
            String(localized: "edit.state.disconnected", defaultValue: "Disconnected")
        }
    }
}

private struct QueueWaiter {
    var pending: Set<UInt64>
    let reply: CheckedContinuation<Void, Never>
}

/// Observer and prompter for the core. It calls in on any thread, partly
/// under its lock: every observer method returns at once and hops to the
/// main actor, and nothing calls back into the core from here.
final class EditBridge: FfiEditObserver, FfiEditPrompter, @unchecked Sendable {
    /// Set once, right after the model created the core and before the
    /// core can call (it calls only after `open`).
    weak var model: EditSessionsModel?

    func sessionChanged(info: FfiEditSessionInfo) {
        Task { @MainActor [weak model] in model?.sessionChanged(info) }
    }

    func sessionRemoved(id: UInt64, reason: String?) {
        Task { @MainActor [weak model] in model?.sessionRemoved(id, reason: reason) }
    }

    func openFile(id: UInt64, localPath: String) {
        Task { @MainActor [weak model] in model?.openFile(id, localPath: localPath) }
    }

    func askUpload(filename: String) async -> FfiUploadAnswer {
        guard let model else { return .skip }
        return await model.askUpload(filename)
    }

    func askOverwriteChanged(filename: String) async -> Bool {
        guard let model else { return false }
        return await model.askOverwrite(filename)
    }
}
