//! File and folder pickers. On Linux the dialog runs on a thread of its own
//! and its result comes back as a command in a later frame (see [`drain`]),
//! so the UI keeps drawing while the dialog is open; elsewhere the dialog
//! is asked right away, as it always was.

use std::path::PathBuf;

use nikgob_view::Command;
#[cfg(target_os = "android")]
use crate::no_rfd as rfd;

#[derive(Clone, Copy)]
enum Kind {
    Files,
    File,
    Folder,
}

/// Several files; `then` makes the command of what was picked.
pub fn files(
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog + Send + 'static,
    then: impl FnOnce(Vec<PathBuf>) -> Command + Send + 'static,
    out: &mut Vec<Command>,
) {
    start(Kind::Files, build, Box::new(then), out);
}

/// One file.
pub fn file(
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog + Send + 'static,
    then: impl FnOnce(PathBuf) -> Command + Send + 'static,
    out: &mut Vec<Command>,
) {
    start(Kind::File, build, Box::new(move |v| then(v.into_iter().next().unwrap_or_default())), out);
}

/// One folder.
pub fn folder(
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog + Send + 'static,
    then: impl FnOnce(PathBuf) -> Command + Send + 'static,
    out: &mut Vec<Command>,
) {
    start(Kind::Folder, build, Box::new(move |v| then(v.into_iter().next().unwrap_or_default())), out);
}

type Then = Box<dyn FnOnce(Vec<PathBuf>) -> Command + Send>;

fn ask(kind: Kind, dialog: rfd::FileDialog) -> Vec<PathBuf> {
    match kind {
        Kind::Files => dialog.pick_files().unwrap_or_default(),
        Kind::File => dialog.pick_file().into_iter().collect(),
        Kind::Folder => dialog.pick_folder().into_iter().collect(),
    }
}

#[cfg(not(target_os = "linux"))]
fn start(
    kind: Kind,
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog,
    then: Then,
    out: &mut Vec<Command>,
) {
    let paths = ask(kind, build(rfd::FileDialog::new()));
    if !paths.is_empty() {
        out.push(then(paths));
    }
}

/// Called every frame: hands the commands of the dialogs that were closed
/// since the last one to `out`, and remembers the context to repaint.
#[cfg(all(
    not(target_os = "android"),
    not(target_os = "linux"),
    not(target_os = "macos")
))]
mod desktop_pick {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, OnceLock};

    pub static BUSY: AtomicBool = AtomicBool::new(false);
    pub static PICKED: Mutex<Vec<(egui::Id, std::path::PathBuf)>> = Mutex::new(Vec::new());
    pub static CTX: OnceLock<egui::Context> = OnceLock::new();
}

#[cfg(not(target_os = "linux"))]
pub fn drain(ctx: &egui::Context, _out: &mut Vec<Command>) {
    #[cfg(any(target_os = "android", target_os = "macos"))]
    let _ = ctx;
    #[cfg(all(not(target_os = "android"), not(target_os = "macos")))]
    {
        let _ = desktop_pick::CTX.get_or_init(|| ctx.clone());
        let picked = std::mem::take(
            &mut *desktop_pick::PICKED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let any = !picked.is_empty();
        for (key, path) in picked {
            ctx.data_mut(|d| d.insert_temp(key, path));
        }
        if any {
            ctx.request_repaint();
        }
    }
}

/// Starts a single-file picker without blocking the egui frame.
pub fn pick_file_into(
    ctx: &egui::Context,
    key: egui::Id,
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog + Send + 'static,
) {
    #[cfg(target_os = "android")]
    {
        let _ = (ctx, key, build);
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(path) = build(rfd::FileDialog::new()).pick_file() {
            ctx.data_mut(|d| d.insert_temp(key, path));
            ctx.request_repaint();
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::sync::atomic::Ordering;
        if linux::BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        let ctx_for_thread = linux::CTX.get().cloned().or_else(|| Some(ctx.clone()));
        let spawned = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let path = build(rfd::FileDialog::new()).pick_file();
                if let Some(path) = path {
                    linux::PICKED
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((key, path));
                }
                linux::BUSY.store(false, Ordering::Release);
                if let Some(ctx) = ctx_for_thread {
                    ctx.request_repaint();
                }
            });
        if spawned.is_err() {
            linux::BUSY.store(false, Ordering::Release);
        }
    }
    #[cfg(all(
        not(target_os = "android"),
        not(target_os = "linux"),
        not(target_os = "macos")
    ))]
    {
        use std::sync::atomic::Ordering;
        if desktop_pick::BUSY.swap(true, Ordering::AcqRel) {
            return;
        }
        let ctx_for_thread = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("file-dialog".into())
            .spawn(move || {
                let path = build(rfd::FileDialog::new()).pick_file();
                if let Some(path) = path {
                    desktop_pick::PICKED
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push((key, path));
                }
                desktop_pick::BUSY.store(false, Ordering::Release);
                ctx_for_thread.request_repaint();
            });
        if spawned.is_err() {
            desktop_pick::BUSY.store(false, Ordering::Release);
        }
    }
}

/// Returns a completed file pick for the requested key.
pub fn take_picked_file(ctx: &egui::Context, key: egui::Id) -> Option<PathBuf> {
    ctx.data_mut(|d| d.remove_temp::<PathBuf>(key))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::atomic::AtomicBool;
    use std::sync::{Mutex, OnceLock};

    pub static BUSY: AtomicBool = AtomicBool::new(false);
    pub static CTX: OnceLock<egui::Context> = OnceLock::new();
    pub static DONE: Mutex<Vec<Box<dyn FnOnce() -> nikgob_view::Command + Send>>> = Mutex::new(Vec::new());
    pub static PICKED: Mutex<Vec<(egui::Id, std::path::PathBuf)>> = Mutex::new(Vec::new());
}

#[cfg(target_os = "linux")]
fn start(
    kind: Kind,
    build: impl FnOnce(rfd::FileDialog) -> rfd::FileDialog + Send + 'static,
    then: Then,
    out: &mut Vec<Command>,
) {
    use std::sync::PoisonError;
    use std::sync::atomic::Ordering;

    let _ = out;
    // One dialog at a time: a second click while it is open does nothing.
    if linux::BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let ctx = linux::CTX.get().cloned();
    let spawned = std::thread::Builder::new().name("file-dialog".into()).spawn(move || {
        let paths = ask(kind, build(rfd::FileDialog::new()));
        if !paths.is_empty() {
            linux::DONE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Box::new(move || then(paths)));
        }
        linux::BUSY.store(false, Ordering::Release);
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    });
    if let Err(e) = spawned {
        log::warn!("cannot open the file dialog: {e}");
        linux::BUSY.store(false, Ordering::Release);
    }
}

#[cfg(target_os = "linux")]
pub fn drain(ctx: &egui::Context, out: &mut Vec<Command>) {
    use std::sync::PoisonError;

    linux::CTX.get_or_init(|| ctx.clone());
    let done = std::mem::take(&mut *linux::DONE.lock().unwrap_or_else(PoisonError::into_inner));
    let had_done = !done.is_empty();
    out.extend(done.into_iter().map(|f| f()));
    let picked = std::mem::take(&mut *linux::PICKED.lock().unwrap_or_else(PoisonError::into_inner));
    let had_picked = !picked.is_empty();
    for (key, path) in picked {
        ctx.data_mut(|d| d.insert_temp(key, path));
    }
    if had_done || had_picked {
        ctx.request_repaint();
    }
}
