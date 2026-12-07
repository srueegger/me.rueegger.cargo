// Cargo - A dual-pane file transfer application for GNOME
// Copyright (C) 2026 Samuel Rüegger
//
// This program is free software; you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation; either version 2 of the License, or
// (at your option) any later version.

//! Watching the local copy of an edited file.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::{gio, glib, prelude::*};

/// How long the folder has to stay quiet before a save counts as done.
const SETTLE: Duration = Duration::from_secs(1);

/// Watches one file through its folder, so editors that save by writing a
/// temporary file and renaming it over the original are seen too.
pub struct DirWatch {
    monitor: Option<gio::FileMonitor>,
    /// The timer that reports once the events have stopped.
    pending: Rc<RefCell<Option<glib::SourceId>>>,
}

/// Whether an event of the folder monitor concerns `name`: written or
/// created in place, or renamed or moved onto it (or away from it).
/// Temporary files of the editor (e.g. `.goutputstream-XXXXXX`) do not.
fn concerns(name: &str, file: &gio::File, other: Option<&gio::File>) -> bool {
    let is_name = |f: &gio::File| f.basename().is_some_and(|b| b.as_os_str() == name);
    is_name(file) || other.is_some_and(is_name)
}

impl DirWatch {
    /// Calls `on_change` once after the events about `file_name` in `dir`
    /// have stopped for a second. Without a monitor (the folder cannot be
    /// watched) nothing is reported.
    pub fn new(dir: &gio::File, file_name: &str, on_change: impl Fn() + 'static) -> DirWatch {
        let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::new(RefCell::new(None));
        let monitor = match dir.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            Ok(monitor) => monitor,
            Err(e) => {
                log::warn!("Cannot watch {}: {e}", dir.uri());
                return DirWatch { monitor: None, pending };
            }
        };
        let name = file_name.to_string();
        let on_change = Rc::new(on_change);
        let timer = pending.clone();
        monitor.connect_changed(move |_, file, other, event| {
            use gio::FileMonitorEvent as E;
            let relevant = matches!(
                event,
                E::Changed
                    | E::ChangesDoneHint
                    | E::Created
                    | E::Deleted
                    | E::AttributeChanged
                    | E::Renamed
                    | E::MovedIn
                    | E::MovedOut
            );
            if !relevant || !concerns(&name, file, other) {
                return;
            }
            // Start the quiet second afresh.
            if let Some(source) = timer.borrow_mut().take() {
                source.remove();
            }
            let timer_done = timer.clone();
            let on_change = on_change.clone();
            let source = glib::timeout_add_local_once(SETTLE, move || {
                timer_done.borrow_mut().take();
                on_change();
            });
            *timer.borrow_mut() = Some(source);
        });
        DirWatch { monitor: Some(monitor), pending }
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        if let Some(monitor) = self.monitor.take() {
            monitor.cancel();
        }
        if let Some(source) = self.pending.borrow_mut().take() {
            source.remove();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib;
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The tests run the default main context; one at a time.
    static MAIN_CONTEXT: Mutex<()> = Mutex::new(());

    /// Holds the default main context for one test.
    struct Exclusive {
        _guard: glib::MainContextAcquireGuard<'static>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl Exclusive {
        fn new() -> Self {
            let lock = MAIN_CONTEXT.lock().unwrap_or_else(|e| e.into_inner());
            static CONTEXT: std::sync::OnceLock<SendContext> = std::sync::OnceLock::new();
            let ctx = &CONTEXT.get_or_init(|| SendContext(glib::MainContext::default())).0;
            Self { _guard: ctx.acquire().unwrap(), _lock: lock }
        }
    }

    /// The default main context, which is shared by all threads anyway.
    struct SendContext(glib::MainContext);
    // SAFETY: GMainContext is thread-safe; it is only kept to borrow it.
    unsafe impl Sync for SendContext {}
    unsafe impl Send for SendContext {}

    /// Iterate the main loop for `ms` milliseconds.
    fn run_for(ms: u64) {
        let ctx = glib::MainContext::default();
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A folder of its own under the temp folder, deleted on drop.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let n = NEXT.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!("cargo-watch-test-{}-{n}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A watch on `name` in a fresh temp folder, with its call counter.
    fn watch(name: &str) -> (TempDir, DirWatch, Rc<Cell<u32>>) {
        let dir = TempDir::new();
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let watch = DirWatch::new(&gio::File::for_path(dir.path()), name, move || {
            counter.set(counter.get() + 1)
        });
        // Let the monitor settle before anything happens in the folder.
        run_for(100);
        (dir, watch, count)
    }

    fn write(path: &Path, text: &str) {
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn edit_watch_detects_in_place_write() {
        let _main = Exclusive::new();
        let (dir, _watch, count) = watch("x.txt");
        write(&dir.path().join("x.txt"), "changed");
        run_for(2000);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn edit_watch_detects_rename_save() {
        let _main = Exclusive::new();
        let (dir, _watch, count) = watch("x");
        write(&dir.path().join("x"), "before");
        run_for(1500);
        count.set(0);
        write(&dir.path().join("x.tmp"), "after");
        std::fs::rename(dir.path().join("x.tmp"), dir.path().join("x")).unwrap();
        run_for(2000);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn edit_watch_bundles_burst() {
        let _main = Exclusive::new();
        let (dir, _watch, count) = watch("x.txt");
        for i in 0..5 {
            write(&dir.path().join("x.txt"), &format!("save {i}"));
            run_for(100);
        }
        run_for(2000);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn edit_watch_ignores_other_files() {
        let _main = Exclusive::new();
        let (dir, _watch, count) = watch("x.txt");
        write(&dir.path().join("other.txt"), "other");
        write(&dir.path().join(".goutputstream-ABC123"), "temp");
        run_for(2000);
        assert_eq!(count.get(), 0);
    }

    #[test]
    fn edit_watch_stops_when_dropped() {
        let _main = Exclusive::new();
        let (dir, watch, count) = watch("x.txt");
        write(&dir.path().join("x.txt"), "changed");
        run_for(200);
        drop(watch);
        run_for(1500);
        assert_eq!(count.get(), 0);
    }
}
