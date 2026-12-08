// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Editing remote files: [`FfiEditSessions`] with its observer and prompter.

use std::path::PathBuf;
use std::sync::Arc;

use cargo_core::connection::runtime;
use cargo_core::edit::{EditId, EditObserver, EditPrompter, EditSessionInfo, EditSessions, EditState, UploadAnswer};

use crate::FfiTransferQueue;

/// Where an edit session stands, mirroring [`EditState`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiEditState {
    /// The first download runs.
    Opening,
    /// The local copy matches the server.
    Open,
    /// An upload is queued or running.
    Uploading,
    /// The upload was paused in the queue.
    Paused,
    /// The local copy has changes that are not on the server.
    Dirty,
    /// The last upload failed with this error.
    Failed { error: String },
    /// Unsent changes of a site that is no longer connected.
    Disconnected,
}

/// What the app shows of a session, mirroring [`EditSessionInfo`].
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiEditSessionInfo {
    pub id: u64,
    pub filename: String,
    pub remote_path: String,
    pub site_key: String,
    pub local_path: String,
    pub state: FfiEditState,
    /// Saves upload without asking.
    pub auto_upload: bool,
}

/// The answer to [`FfiEditPrompter::ask_upload`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiUploadAnswer {
    Upload { dont_ask_again: bool },
    /// Also the answer when the dialog is closed.
    Skip,
}

/// Receives everything the sessions do, like [`EditObserver`].
///
/// Called on any thread, partly while the sessions' lock is held: return
/// quickly, do not call back into [`FfiEditSessions`], hop to the main
/// actor yourself.
#[uniffi::export(with_foreign)]
pub trait FfiEditObserver: Send + Sync {
    /// A session was added or changed.
    fn session_changed(&self, info: FfiEditSessionInfo);
    /// A session ended. `reason` is the error when the first download
    /// failed; `None` otherwise (closed, cancelled, disconnected).
    fn session_removed(&self, id: u64, reason: Option<String>);
    /// Open `local_path` in the system's editor for its type.
    fn open_file(&self, id: u64, local_path: String);
}

/// The two questions of an edit session, like [`EditPrompter`].
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait FfiEditPrompter: Send + Sync {
    /// The file was saved with changes: upload it?
    async fn ask_upload(&self, filename: String) -> FfiUploadAnswer;
    /// Someone else changed (or removed) the file on the server since it was
    /// opened: overwrite it anyway?
    async fn ask_overwrite_changed(&self, filename: String) -> bool;
}

/// All edit sessions of a window. Give it to [`FfiTransferQueue::new`] as
/// `edits` and to [`attach`](Self::attach).
#[derive(uniffi::Object)]
pub struct FfiEditSessions {
    sessions: Arc<EditSessions>,
}

impl FfiEditSessions {
    pub(crate) fn core(&self) -> &Arc<EditSessions> {
        &self.sessions
    }
}

#[uniffi::export]
impl FfiEditSessions {
    /// `cache_root` holds one folder per session.
    #[uniffi::constructor]
    pub fn new(cache_root: String, observer: Arc<dyn FfiEditObserver>, prompter: Arc<dyn FfiEditPrompter>) -> Arc<Self> {
        Arc::new(Self {
            sessions: EditSessions::new(
                PathBuf::from(cache_root),
                Arc::new(EditObserverBridge(observer)),
                Arc::new(EditPrompterBridge(prompter)),
            ),
        })
    }

    /// New sessions use `queue` (which must have been created with these
    /// sessions as `edits`). Disconnected sessions of `site_key` become
    /// `Dirty` again.
    pub fn attach(&self, queue: Arc<FfiTransferQueue>, site_key: String) {
        self.sessions.attach(queue.core(), site_key);
    }

    /// The connection goes away: sessions without unsent changes end.
    pub fn detach(&self) {
        self.sessions.detach();
    }

    /// Start editing `remote_path` of the attached site. `None` without an
    /// attached queue.
    pub fn open(&self, remote_path: String) -> Option<u64> {
        self.sessions.open(&remote_path).map(|id| id.0)
    }

    /// The local copy may have changed (the editor saved).
    pub fn file_changed(&self, id: u64) {
        self.sessions.file_changed(EditId(id));
    }

    /// Like `file_changed`, without the upload question.
    pub fn upload_now(&self, id: u64) {
        self.sessions.upload_now(EditId(id));
    }

    /// "Close" answered with "Upload": upload like `upload_now`, then end
    /// the session once everything is on the server (saves during the
    /// upload included). A failed or refused upload keeps the session.
    pub fn close_after_upload(&self, id: u64) {
        self.sessions.close_after_upload(EditId(id));
    }

    /// End a session without asking; its folder is deleted.
    pub fn close(&self, id: u64) {
        self.sessions.close(EditId(id));
    }

    /// Whether the sessions still need `queue`: keep a detached queue (and
    /// its connection) until this is false and the queue is idle.
    pub fn holds_queue(&self, queue: Arc<FfiTransferQueue>) -> bool {
        self.sessions.holds_queue(queue.core())
    }

    pub fn sessions(&self) -> Vec<FfiEditSessionInfo> {
        self.sessions.sessions().into_iter().map(Into::into).collect()
    }

    /// Sessions whose changes are not (or not yet) on the server, saves not
    /// reported yet included (reads the local copies).
    pub fn unsent(&self) -> Vec<FfiEditSessionInfo> {
        self.sessions.unsent().into_iter().map(Into::into).collect()
    }

    /// End every session and delete the cache root, for quitting.
    pub fn discard_all(&self) {
        self.sessions.discard_all();
    }
}

/// The `error` of a `Skipped` status that means: the server file changed
/// since it was opened for editing. A token, not a text.
#[uniffi::export]
pub fn remote_changed_note() -> String {
    cargo_core::transfer::REMOTE_CHANGED.to_string()
}

struct EditObserverBridge(Arc<dyn FfiEditObserver>);

impl EditObserver for EditObserverBridge {
    fn session_changed(&self, info: EditSessionInfo) {
        self.0.session_changed(info.into());
    }
    fn session_removed(&self, id: EditId, reason: Option<String>) {
        self.0.session_removed(id.0, reason);
    }
    fn open_file(&self, id: EditId, local_path: PathBuf) {
        self.0.open_file(id.0, local_path.display().to_string());
    }
}

pub(crate) struct EditPrompterBridge(pub(crate) Arc<dyn FfiEditPrompter>);

/// Fail safe: a panic or a dropped callback in the app (the task ends with
/// a `JoinError`) answers "skip" and "no", so the session ends up with its
/// changes unsent instead of waiting for ever. No timeout: a dialog may stay
/// open as long as the user likes.
#[async_trait::async_trait]
impl EditPrompter for EditPrompterBridge {
    async fn ask_upload(&self, filename: &str) -> UploadAnswer {
        let prompter = self.0.clone();
        let filename = filename.to_string();
        match runtime().spawn(async move { prompter.ask_upload(filename).await }).await {
            Ok(FfiUploadAnswer::Upload { dont_ask_again }) => UploadAnswer::Upload { dont_ask_again },
            Ok(FfiUploadAnswer::Skip) | Err(_) => UploadAnswer::Skip,
        }
    }
    async fn ask_overwrite_changed(&self, filename: &str) -> bool {
        let prompter = self.0.clone();
        let filename = filename.to_string();
        matches!(runtime().spawn(async move { prompter.ask_overwrite_changed(filename).await }).await, Ok(true))
    }
}

impl From<EditState> for FfiEditState {
    fn from(s: EditState) -> Self {
        match s {
            EditState::Opening => Self::Opening,
            EditState::Open => Self::Open,
            EditState::Uploading => Self::Uploading,
            EditState::Paused => Self::Paused,
            EditState::Dirty => Self::Dirty,
            EditState::Failed(error) => Self::Failed { error },
            EditState::Disconnected => Self::Disconnected,
        }
    }
}

impl From<EditSessionInfo> for FfiEditSessionInfo {
    fn from(i: EditSessionInfo) -> Self {
        Self {
            id: i.id.0,
            filename: i.filename,
            remote_path: i.remote_path,
            site_key: i.site_key,
            local_path: i.local_path.display().to_string(),
            state: i.state.into(),
            auto_upload: i.auto_upload,
        }
    }
}
