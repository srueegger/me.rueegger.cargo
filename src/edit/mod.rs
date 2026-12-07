// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! GTK side of editing remote files.
//!
//! The sessions live in `cargo-core` ([`EditSessions`]). This type forwards
//! their events into the GTK main loop, opens the local copy with the
//! default app (through the portal in the Flatpak), watches its folder and
//! keeps the rows of the "Edited Files" section.

pub mod watch;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use cargo_core::edit::{
    EditId, EditObserver, EditPrompter, EditSessionInfo, EditSessions, EditState, UploadAnswer,
};
use cargo_core::transfer::{TransferObserver, TransferQueue};
use gettextrs::{gettext, pgettext};
use gtk::{gio, glib};
use libadwaita as adw;

use crate::dialogs;
use crate::window::CargoWindow;
use watch::DirWatch;

/// Events of the core sessions, delivered to the GTK main loop.
enum EditEvent {
    Changed(EditSessionInfo),
    Removed(EditId, Option<String>),
    Open(EditId, PathBuf),
    AskUpload(String, async_channel::Sender<UploadAnswer>),
    AskOverwrite(String, async_channel::Sender<bool>),
}

/// Runs on tokio threads; only forwards into the channel.
struct ChannelBridge {
    tx: async_channel::Sender<EditEvent>,
}

impl ChannelBridge {
    fn send(&self, event: EditEvent) -> bool {
        self.tx.try_send(event).is_ok()
    }
}

impl EditObserver for ChannelBridge {
    fn session_changed(&self, info: EditSessionInfo) {
        self.send(EditEvent::Changed(info));
    }
    fn session_removed(&self, id: EditId, reason: Option<String>) {
        self.send(EditEvent::Removed(id, reason));
    }
    fn open_file(&self, id: EditId, local_path: PathBuf) {
        self.send(EditEvent::Open(id, local_path));
    }
}

/// Always answers: a lost question (no main loop, no window, dialog gone)
/// is "Don't Upload", or the session would stay busy for good.
#[async_trait::async_trait]
impl EditPrompter for ChannelBridge {
    async fn ask_upload(&self, filename: &str) -> UploadAnswer {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        if !self.send(EditEvent::AskUpload(filename.to_string(), reply_tx)) {
            return UploadAnswer::Skip;
        }
        reply_rx.recv().await.unwrap_or(UploadAnswer::Skip)
    }

    async fn ask_overwrite_changed(&self, filename: &str) -> bool {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        if !self.send(EditEvent::AskOverwrite(filename.to_string(), reply_tx)) {
            return false;
        }
        reply_rx.recv().await.unwrap_or(false)
    }
}

/// The state of a session as the row shows it.
pub fn state_label(state: &EditState) -> String {
    match state {
        EditState::Opening => pgettext("edit session", "Opening"),
        EditState::Open => pgettext("edit session", "Open"),
        EditState::Uploading => pgettext("edit session", "Uploading"),
        EditState::Paused => pgettext("edit session", "Paused"),
        EditState::Dirty => pgettext("edit session", "Changes not uploaded"),
        EditState::Disconnected => pgettext("edit session", "Disconnected"),
        EditState::Failed(error) if error.is_empty() => gettext("Failed"),
        EditState::Failed(error) => gettext("Failed: %s").replace("%s", error),
    }
}

/// Whether a row offers "Upload": its changes are not on the server and its
/// site is the connected one.
pub fn offers_upload(info: &EditSessionInfo, connected_site: Option<&str>) -> bool {
    matches!(info.state, EditState::Dirty | EditState::Failed(_) | EditState::Disconnected)
        && connected_site == Some(info.site_key.as_str())
}

/// What a row of the "Edited Files" section shows.
#[derive(Debug, Clone)]
pub struct EditRow {
    pub info: EditSessionInfo,
    pub can_upload: bool,
}

pub struct GtkEditSessions {
    core: Arc<EditSessions>,
    /// `glib::BoxedAnyObject`s holding an [`EditRow`].
    store: gio::ListStore,
    /// The sessions as last reported, by id.
    sessions: RefCell<HashMap<EditId, EditSessionInfo>>,
    /// How many changes each session reported so far.
    reports: RefCell<HashMap<EditId, u64>>,
    /// Folder monitors of the opened sessions.
    watches: RefCell<HashMap<EditId, DirWatch>>,
    /// Site of the connected queue.
    site: RefCell<Option<String>>,
    /// The connected queue.
    queue: RefCell<Option<Arc<TransferQueue>>>,
    /// Queues of closed connections kept for sessions that may still
    /// upload over them (an upload started on the disconnect, or the
    /// question about a change on the server after it), by site.
    pinned: RefCell<Vec<(String, Arc<TransferQueue>)>>,
    /// Called after a pinned queue was let go.
    on_released: RefCell<Option<Box<dyn Fn()>>>,
    /// Called after sessions were added or removed.
    on_changed: RefCell<Option<Box<dyn Fn()>>>,
}

impl std::fmt::Debug for GtkEditSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GtkEditSessions").finish_non_exhaustive()
    }
}

/// Where the local copies go: `~/.cache/cargo/edit` (in the Flatpak under
/// `~/.var/app/me.rueegger.cargo/cache`).
fn cache_root() -> PathBuf {
    glib::user_cache_dir().join("cargo").join("edit")
}

impl GtkEditSessions {
    pub fn new(window: &CargoWindow) -> Rc<Self> {
        let root = cache_root();
        // Copies of an earlier run that ended without cleaning up; the
        // application is unique, so nothing else uses them.
        if let Err(e) = std::fs::remove_dir_all(&root) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Cannot delete {}: {e}", root.display());
            }
        }
        let (tx, rx) = async_channel::unbounded();
        let bridge = Arc::new(ChannelBridge { tx });
        let sessions = Rc::new(Self {
            core: EditSessions::new(root, bridge.clone(), bridge),
            store: gio::ListStore::new::<glib::BoxedAnyObject>(),
            sessions: RefCell::new(HashMap::new()),
            reports: RefCell::new(HashMap::new()),
            watches: RefCell::new(HashMap::new()),
            site: RefCell::new(None),
            queue: RefCell::new(None),
            pinned: RefCell::new(Vec::new()),
            on_released: RefCell::new(None),
            on_changed: RefCell::new(None),
        });

        let owned = sessions.clone();
        let window_weak = window.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(event) = rx.recv().await {
                owned.handle(window_weak.upgrade().as_ref(), event);
            }
        });
        sessions
    }

    /// Rows for the "Edited Files" section.
    pub fn store(&self) -> &gio::ListStore {
        &self.store
    }

    pub fn has_sessions(&self) -> bool {
        self.store.n_items() > 0
    }

    /// `f` runs after sessions were added or removed.
    pub fn connect_changed(&self, f: impl Fn() + 'static) {
        *self.on_changed.borrow_mut() = Some(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.on_changed.borrow().as_ref() {
            f();
        }
    }

    /// The observer for a new core queue: forwards to `inner` and lets the
    /// sessions follow their own items.
    pub fn queue_observer(&self, inner: Arc<dyn TransferObserver>) -> Arc<dyn TransferObserver> {
        self.core.queue_observer(inner)
    }

    /// New sessions go to `queue` (of the site `site_key`). Disconnected
    /// sessions of the same site can be uploaded again.
    pub fn attach(&self, queue: &Arc<TransferQueue>, site_key: String) {
        self.core.attach(queue, site_key.clone());
        *self.site.borrow_mut() = Some(site_key.clone());
        *self.queue.borrow_mut() = Some(queue.clone());
        // The sessions of this site use the new queue from now on.
        self.release_pinned(|site| site == site_key);
        self.refresh_rows();
    }

    /// The connection is gone: sessions without unsent changes end, the
    /// others stay as "Disconnected". The queue stays alive while sessions
    /// of its site may still upload over it.
    pub fn detach(&self) {
        self.core.detach();
        let site = self.site.borrow_mut().take();
        let queue = self.queue.borrow_mut().take();
        if let (Some(site), Some(queue)) = (site, queue) {
            if self.may_upload(&site) {
                self.pinned.borrow_mut().push((site, queue));
            }
        }
        self.refresh_rows();
    }

    /// `f` runs after the sessions let go of a queue of a closed connection.
    pub fn connect_released(&self, f: impl Fn() + 'static) {
        *self.on_released.borrow_mut() = Some(Box::new(f));
    }

    /// Sessions of `site` that are not just waiting for a reconnect.
    fn may_upload(&self, site: &str) -> bool {
        self.core.sessions().iter().any(|s| s.site_key == site && s.state != EditState::Disconnected)
    }

    /// Let go of the pinned queues whose site matches `release`.
    fn release_pinned(&self, release: impl Fn(&str) -> bool) {
        let before = self.pinned.borrow().len();
        self.pinned.borrow_mut().retain(|(site, _)| !release(site));
        if self.pinned.borrow().len() != before {
            if let Some(f) = self.on_released.borrow().as_ref() {
                f();
            }
        }
    }

    /// The site of the connected queue.
    pub fn site(&self) -> Option<String> {
        self.site.borrow().clone()
    }

    /// Start editing `remote_path` of the connected site (or open the
    /// editor again for a session that has it already).
    pub fn edit(&self, remote_path: &str) -> bool {
        self.core.open(remote_path).is_some()
    }

    pub fn upload_now(&self, id: EditId) {
        self.core.upload_now(id);
    }

    /// Upload the changes of `ids` and wait (at most `limit`) until each
    /// of them has reported its next state: its upload is in the queue, it
    /// turned out unchanged, a question was answered, or it ended. Before
    /// a disconnect, so the uploads are queued while the queue is current.
    pub async fn upload_and_wait(&self, ids: &[EditId], limit: Duration) {
        let marks: Vec<(EditId, u64)> = ids.iter().map(|id| (*id, self.report_count(*id))).collect();
        for id in ids {
            self.core.upload_now(*id);
        }
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            let done = marks
                .iter()
                .all(|(id, mark)| !self.sessions.borrow().contains_key(id) || self.report_count(*id) > *mark);
            if done {
                return;
            }
            glib::timeout_future(Duration::from_millis(50)).await;
        }
        log::warn!("Edited files were not queued for upload in time");
    }

    fn report_count(&self, id: EditId) -> u64 {
        self.reports.borrow().get(&id).copied().unwrap_or(0)
    }

    /// End a session without asking; its folder is deleted.
    pub fn close(&self, id: EditId) {
        self.core.close(id);
    }

    pub fn session(&self, id: EditId) -> Option<EditSessionInfo> {
        self.sessions.borrow().get(&id).cloned()
    }

    /// Sessions whose changes are not (or not yet) on the server.
    pub fn unsent(&self) -> Vec<EditSessionInfo> {
        self.core.unsent()
    }

    /// End every session and delete their copies (quitting).
    pub fn discard_all(&self) {
        self.watches.borrow_mut().clear();
        self.core.discard_all();
        self.release_pinned(|_| true);
    }

    fn row_object(&self, info: &EditSessionInfo) -> glib::BoxedAnyObject {
        let can_upload = offers_upload(info, self.site.borrow().as_deref());
        glib::BoxedAnyObject::new(EditRow { info: info.clone(), can_upload })
    }

    fn position(&self, id: EditId) -> Option<u32> {
        (0..self.store.n_items()).find(|&i| {
            self.store
                .item(i)
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|obj| obj.borrow::<EditRow>().info.id == id)
        })
    }

    /// Rebuild every row (the connected site changed, so did "Upload").
    fn refresh_rows(&self) {
        let rows: Vec<glib::BoxedAnyObject> = (0..self.store.n_items())
            .filter_map(|i| self.store.item(i).and_downcast::<glib::BoxedAnyObject>())
            .map(|obj| {
                let info = obj.borrow::<EditRow>().info.clone();
                self.row_object(&info)
            })
            .collect();
        self.store.splice(0, self.store.n_items(), &rows);
    }

    fn handle(&self, window: Option<&CargoWindow>, event: EditEvent) {
        let settles = matches!(event, EditEvent::Changed(_) | EditEvent::Removed(..));
        self.dispatch(window, event);
        if settles && !self.pinned.borrow().is_empty() {
            self.release_pinned(|site| !self.may_upload(site));
        }
    }

    fn dispatch(&self, window: Option<&CargoWindow>, event: EditEvent) {
        match event {
            EditEvent::Changed(info) => {
                let row = self.row_object(&info);
                let id = info.id;
                *self.reports.borrow_mut().entry(id).or_default() += 1;
                self.sessions.borrow_mut().insert(id, info);
                match self.position(id) {
                    Some(position) => self.store.splice(position, 1, &[row]),
                    None => {
                        self.store.append(&row);
                        self.changed();
                    }
                }
            }
            EditEvent::Removed(id, reason) => {
                self.watches.borrow_mut().remove(&id);
                let info = self.sessions.borrow_mut().remove(&id);
                self.reports.borrow_mut().remove(&id);
                if let Some(position) = self.position(id) {
                    self.store.remove(position);
                }
                if let (Some(window), Some(info), Some(reason)) = (window, info, reason) {
                    window.show_toast(&could_not_open(&info.filename, &reason));
                }
                self.changed();
            }
            EditEvent::Open(id, path) => self.open(window, id, path),
            EditEvent::AskUpload(filename, reply) => match window {
                Some(window) => {
                    let window = window.clone();
                    glib::spawn_future_local(async move {
                        let answer = dialogs::ask_upload_dialog(&window, &filename).await;
                        let _ = reply.send(answer).await;
                    });
                }
                None => {
                    let _ = reply.try_send(UploadAnswer::Skip);
                }
            },
            EditEvent::AskOverwrite(filename, reply) => match window {
                Some(window) => {
                    let window = window.clone();
                    glib::spawn_future_local(async move {
                        let answer = dialogs::ask_overwrite_changed_dialog(&window, &filename).await;
                        let _ = reply.send(answer).await;
                    });
                }
                None => {
                    let _ = reply.try_send(false);
                }
            },
        }
    }

    /// Watch the copy's folder (from the first open on) and hand the copy
    /// to the default app. Nothing waits for the launch: without a portal
    /// it may never answer.
    fn open(&self, window: Option<&CargoWindow>, id: EditId, path: PathBuf) {
        if !self.watches.borrow().contains_key(&id) {
            if let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) {
                let core = Arc::downgrade(&self.core);
                let watch = DirWatch::new(&gio::File::for_path(dir), name, move || {
                    if let Some(core) = core.upgrade() {
                        core.file_changed(id);
                    }
                });
                self.watches.borrow_mut().insert(id, watch);
            }
        }
        let Some(window) = window else { return };
        let file = gio::File::for_path(&path);
        let launcher = gtk::FileLauncher::new(Some(&file));
        launcher.set_writable(true);
        let filename = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let window_weak = window.downgrade();
        launcher.launch(Some(window), gio::Cancellable::NONE, move |result| {
            if let (Err(e), Some(window)) = (result, window_weak.upgrade()) {
                // Closing the app chooser is no error worth a toast.
                if !e.matches(gtk::DialogError::Dismissed) && !e.matches(gio::IOErrorEnum::Cancelled) {
                    window.show_toast(&could_not_open(&filename, e.message()));
                }
            }
        });
    }
}

/// "Could not open “index.php”: reason".
fn could_not_open(filename: &str, reason: &str) -> String {
    gettext("Could not open “%s”: %s").replacen("%s", filename, 1).replacen("%s", reason, 1)
}

/// Widgets of one row of the "Edited Files" section.
pub struct EditRowWidget {
    pub row: gtk::ListBoxRow,
    pub upload: gtk::Button,
    pub close: gtk::Button,
}

impl EditRowWidget {
    pub fn new(row: &EditRow) -> Self {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        container.set_margin_start(8);
        container.set_margin_end(8);
        container.set_margin_top(4);
        container.set_margin_bottom(4);

        let icon = gtk::Image::from_icon_name("document-edit-symbolic");
        container.append(&icon);

        let filename = gtk::Label::new(Some(&row.info.filename));
        filename.set_xalign(0.0);
        filename.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        filename.set_width_chars(20);
        filename.set_tooltip_text(Some(&row.info.remote_path));
        container.append(&filename);

        let site = gtk::Label::new(Some(&row.info.site_key));
        site.set_xalign(0.0);
        site.set_hexpand(true);
        site.set_ellipsize(gtk::pango::EllipsizeMode::End);
        site.add_css_class("caption");
        site.add_css_class("dimmed");
        container.append(&site);

        let state_text = state_label(&row.info.state);
        let state = gtk::Label::new(Some(&state_text));
        state.set_width_chars(25);
        state.set_xalign(1.0);
        state.set_ellipsize(gtk::pango::EllipsizeMode::End);
        state.set_tooltip_text(Some(&state_text));
        state.add_css_class("caption");
        if matches!(row.info.state, EditState::Failed(_)) {
            state.add_css_class("error");
        } else {
            state.add_css_class("dimmed");
        }
        container.append(&state);

        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 2);
        button_box.set_valign(gtk::Align::Center);
        let upload = Self::button("go-up-symbolic", &gettext("Upload"));
        upload.set_visible(row.can_upload);
        button_box.append(&upload);
        let close = Self::button("window-close-symbolic", &gettext("Close"));
        button_box.append(&close);
        container.append(&button_box);

        let list_row = gtk::ListBoxRow::new();
        list_row.set_activatable(false);
        list_row.set_child(Some(&container));
        Self { row: list_row, upload, close }
    }

    fn button(icon: &str, label: &str) -> gtk::Button {
        let button = gtk::Button::from_icon_name(icon);
        button.set_tooltip_text(Some(label));
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        button.add_css_class("flat");
        button.add_css_class("circular");
        button
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(state: EditState, site: &str) -> EditSessionInfo {
        EditSessionInfo {
            id: EditId(1),
            filename: "index.php".into(),
            remote_path: "/www/index.php".into(),
            site_key: site.into(),
            local_path: PathBuf::from("/tmp/1/index.php"),
            state,
            auto_upload: false,
        }
    }

    #[test]
    fn upload_offered_for_unsent_changes_of_the_connected_site() {
        for state in [EditState::Dirty, EditState::Failed("550".into()), EditState::Disconnected] {
            assert!(offers_upload(&info(state.clone(), "a@host"), Some("a@host")), "{state:?}");
            assert!(!offers_upload(&info(state.clone(), "a@host"), Some("b@host")), "{state:?}");
            assert!(!offers_upload(&info(state.clone(), "a@host"), None), "{state:?}");
        }
        for state in [EditState::Opening, EditState::Open, EditState::Uploading, EditState::Paused] {
            assert!(!offers_upload(&info(state.clone(), "a@host"), Some("a@host")), "{state:?}");
        }
    }

    #[test]
    fn state_labels() {
        assert_eq!(state_label(&EditState::Opening), "Opening");
        assert_eq!(state_label(&EditState::Open), "Open");
        assert_eq!(state_label(&EditState::Uploading), "Uploading");
        assert_eq!(state_label(&EditState::Paused), "Paused");
        assert_eq!(state_label(&EditState::Dirty), "Changes not uploaded");
        assert_eq!(state_label(&EditState::Disconnected), "Disconnected");
        assert_eq!(state_label(&EditState::Failed("550 Denied".into())), "Failed: 550 Denied");
    }

    #[test]
    fn could_not_open_fills_name_and_reason() {
        assert_eq!(could_not_open("a.txt", "No app"), "Could not open “a.txt”: No app");
    }
}
