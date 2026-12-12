//! Inbox watcher: files dropped into `Inbox/` are imported once they stop
//! changing; `.torrent` files are reported to the runtime.
//!
//! Events are debounced per path: a file is released after [`SETTLE`] without
//! activity and a stable size that can be opened for reading, so half-copied
//! files are not touched.

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nikgob_core::model::SourceOrigin;
use notify::{EventKind, RecursiveMode, Watcher};

use crate::error::{ImportError, Result};
use crate::events::ImportEvent;
use crate::fsutil;
use crate::importer::Importer;
use crate::sanitize::long_path;

/// Quiet time before a new file counts as complete.
pub const SETTLE: Duration = Duration::from_millis(1500);
const TICK: Duration = Duration::from_millis(250);
/// A file that still cannot be opened after this long is dropped from the queue.
const GIVE_UP: Duration = Duration::from_secs(300);

/// Stops watching when dropped.
pub struct InboxWatcher {
    watcher: Option<notify::RecommendedWatcher>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for InboxWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Disconnect the event sender before joining an idle receiver.
        drop(self.watcher.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Waiting {
    since: Instant,
    last_event: Instant,
    last_size: Option<u64>,
}

impl Importer {
    /// Watches `Inbox/` (created if missing). Files already there are picked up
    /// too. Everything is reported on [`Importer::subscribe`]. Must be called
    /// inside a tokio runtime.
    pub fn watch_inbox(&self) -> Result<InboxWatcher> {
        let inbox = self.config().inbox_dir.clone();
        fsutil::create_dir_all(&inbox)?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|_| ImportError::Other("watch_inbox needs a tokio runtime".into()))?;
        let (tx, rx) = mpsc::channel();
        let mut watcher = notify::recommended_watcher(move |res| {
            let _ = tx.send(res);
        })
        .map_err(|e| ImportError::Other(format!("cannot watch the Inbox: {e}")))?;
        watcher
            .watch(&inbox, RecursiveMode::Recursive)
            .map_err(|e| ImportError::Other(format!("cannot watch the Inbox: {e}")))?;

        let stop = Arc::new(AtomicBool::new(false));
        let importer = self.clone();
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("inbox-watcher".into())
            .spawn(move || watch_loop(importer, handle, rx, stop2))
            .map_err(|e| ImportError::Other(e.to_string()))?;
        Ok(InboxWatcher {
            watcher: Some(watcher),
            stop,
            thread: Some(thread),
        })
    }
}

fn hidden(path: &std::path::Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

/// Splits the settled paths into the ones imported now and the ones held
/// back: a path in a folder that has a cue sheet (settled or not) waits
/// while any other file of that folder is still settling, so a sheet never
/// pulls in an image that is still being copied, and an image never goes
/// without its sheet.
fn split_ready<'a>(ready: Vec<PathBuf>, waiting: impl Iterator<Item = &'a PathBuf>) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let waiting: Vec<&PathBuf> = waiting.collect();
    let unsettled: std::collections::HashSet<&std::path::Path> = waiting
        .iter()
        .filter(|p| !ready.contains(p))
        .filter_map(|p| p.parent())
        .collect();
    let sheets: std::collections::HashSet<&std::path::Path> = waiting
        .iter()
        .copied()
        .chain(ready.iter())
        .filter(|p| fsutil::is_cue_file(p))
        .filter_map(|p| p.parent())
        .collect();
    let (held, go): (Vec<PathBuf>, Vec<PathBuf>) = ready
        .iter()
        .cloned()
        .partition(|p| p.parent().is_some_and(|d| sheets.contains(d) && unsettled.contains(d)));
    (go, held)
}

fn watch_loop(
    importer: Importer,
    runtime: tokio::runtime::Handle,
    rx: mpsc::Receiver<notify::Result<notify::Event>>,
    stop: Arc<AtomicBool>,
) {
    let inbox = importer.config().inbox_dir.clone();
    let mut waiting: HashMap<PathBuf, Waiting> = HashMap::new();
    let track = |p: PathBuf, waiting: &mut HashMap<PathBuf, Waiting>| {
        let now = Instant::now();
        waiting
            .entry(p)
            .and_modify(|w| w.last_event = now)
            .or_insert(Waiting {
                since: now,
                last_event: now,
                last_size: None,
            });
    };
    // Files that were there before we started (cue sheets too: an APE
    // image is found through its sheet).
    let found = fsutil::scan_import(std::slice::from_ref(&inbox));
    for p in found.audio.into_iter().chain(found.torrents).chain(found.cues).chain(found.images) {
        track(p, &mut waiting);
    }

    while !stop.load(Ordering::Relaxed) {
        let event = if waiting.is_empty() {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        } else {
            rx.recv_timeout(TICK)
        };
        match event {
            Ok(Ok(ev)) => {
                if matches!(ev.kind, EventKind::Create(_) | EventKind::Modify(_) | EventKind::Any) {
                    for p in ev.paths {
                        if hidden(&p) {
                            continue;
                        }
                        if p.is_dir() {
                            let found = fsutil::scan_import(std::slice::from_ref(&p));
                            for f in found.audio.into_iter().chain(found.torrents).chain(found.cues).chain(found.images) {
                                track(f, &mut waiting);
                            }
                        } else if fsutil::is_audio_file(&p)
                            || fsutil::is_torrent_file(&p)
                            || fsutil::is_cue_file(&p)
                            || fsutil::is_sheet_image_file(&p)
                        {
                            track(p, &mut waiting);
                        }
                    }
                }
            }
            Ok(Err(e)) => log::warn!("inbox watcher: {e}"),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        let now = Instant::now();
        let mut ready: Vec<PathBuf> = Vec::new();
        let mut gone: Vec<PathBuf> = Vec::new();
        for (path, w) in waiting.iter_mut() {
            if now.duration_since(w.last_event) < SETTLE {
                continue;
            }
            let size = std::fs::metadata(long_path(path)).map(|m| m.len()).ok();
            match size {
                None => gone.push(path.clone()),
                Some(s) if w.last_size == Some(s) && File::open(long_path(path)).is_ok() => {
                    ready.push(path.clone());
                }
                Some(s) => {
                    w.last_size = Some(s);
                    w.last_event = now;
                    if now.duration_since(w.since) > GIVE_UP {
                        gone.push(path.clone());
                    }
                }
            }
        }
        for p in gone {
            waiting.remove(&p);
        }
        // A folder with a cue sheet goes as a whole: neither the sheet
        // nor an image of it is imported while a file next to them is
        // still being written.
        let (ready, _held) = split_ready(ready, waiting.keys());
        if ready.is_empty() {
            continue;
        }
        let mut batch = Vec::new();
        for p in ready {
            waiting.remove(&p);
            if fsutil::is_torrent_file(&p) {
                let _ = importer
                    .inner
                    .events
                    .send(ImportEvent::TorrentFound(p));
            } else {
                batch.push(p);
            }
        }
        if !batch.is_empty() {
            batch.sort();
            let _enter = runtime.enter();
            let _job = importer.import_paths(batch, SourceOrigin::Inbox);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sheet_waits_for_the_image_still_being_copied() {
        let dir = PathBuf::from("Inbox").join("Album");
        let (cue, wav, other) = (dir.join("a.cue"), dir.join("a.wav"), PathBuf::from("Inbox").join("x.flac"));
        // The sheet settled, the image did not: the sheet is held, a file
        // of another folder goes.
        let waiting = [cue.clone(), wav.clone(), other.clone()];
        let (go, held) = split_ready(vec![cue.clone(), other.clone()], waiting.iter());
        assert_eq!(go, vec![other.clone()]);
        assert_eq!(held, vec![cue.clone()]);
        // The image settled first: it waits for its sheet.
        let (go, held) = split_ready(vec![wav.clone()], waiting.iter());
        assert!(go.is_empty());
        assert_eq!(held, vec![wav.clone()]);
        // Both settled: they go together.
        let (go, _) = split_ready(vec![cue.clone(), wav.clone()], [cue.clone(), wav.clone()].iter());
        assert_eq!(go, vec![cue, wav]);
        // A folder without a sheet is not held.
        let plain = PathBuf::from("Inbox").join("P");
        let both = [plain.join("1.flac"), plain.join("2.flac")];
        let (go, _) = split_ready(vec![both[0].clone()], both.iter());
        assert_eq!(go, vec![both[0].clone()]);
    }
}
