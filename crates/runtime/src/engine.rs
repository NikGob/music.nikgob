//! The audio engine as the worker drives it: [`Playback`] plus what was
//! last handed to it as the next item, so the same next item is not handed
//! over again (the engine would reopen its file or stream for nothing,
//! right next to a gapless join).

use std::ops::{Deref, DerefMut};

use nikgob_core::model::{SourceId, SourceKind};

use crate::{PlayRequest, Playback};

/// [`Playback`] that remembers the next item it holds. Every call goes to
/// the engine as it is (through `Deref`), except the ones below, which
/// keep that memory right.
pub(crate) struct Engine {
    inner: Box<dyn Playback>,
    /// The request last handed over with `set_next`, as the engine holds
    /// it now (its speed and gain follow `set_speed` and `set_gain`). None
    /// when nothing was handed or the engine let it go.
    next: Option<PlayRequest>,
    /// The library source that request plays, when it was handed with one.
    next_source: Option<(SourceId, SourceKind)>,
}

impl Engine {
    pub(crate) fn new(inner: Box<dyn Playback>) -> Self {
        Self { inner, next: None, next_source: None }
    }

    /// [`Self::set_next`] of the next item from the library source
    /// `source`, remembered for [`Self::take_next`].
    pub(crate) fn set_next_from(&mut self, item: PlayRequest, source: SourceId, kind: SourceKind) {
        self.set_next(Some(item));
        self.next_source = Some((source, kind));
    }

    /// The engine took the next item `id` over (a gapless join): the request
    /// and the source it was handed with, if it was; the engine no longer
    /// holds it as the next item.
    pub(crate) fn take_next(&mut self, id: u64) -> Option<(PlayRequest, SourceId, SourceKind)> {
        if !self.next.as_ref().is_some_and(|n| n.id == id) {
            return None;
        }
        let req = self.next.take()?;
        let (source, kind) = self.next_source.take()?;
        Some((req, source, kind))
    }

    /// Hands `item` over as the next item, unless the engine already holds
    /// exactly that one (the same entry from the same source at the same
    /// speed and gain). The absence of a request also means the slot is clear.
    pub(crate) fn set_next(&mut self, item: Option<PlayRequest>) {
        if item == self.next {
            return;
        }
        self.next = item.clone();
        self.next_source = None;
        self.inner.set_next(item);
    }

    /// A new item plays: the engine drops what it had prepared.
    pub(crate) fn play(&mut self, item: PlayRequest) {
        self.next = None;
        self.next_source = None;
        self.inner.play(item);
    }

    pub(crate) fn stop(&mut self) {
        self.next = None;
        self.next_source = None;
        self.inner.stop();
    }

    /// Another device: a restarted engine holds nothing.
    pub(crate) fn set_device(&mut self, device: Option<String>) -> bool {
        self.next = None;
        self.next_source = None;
        self.inner.set_device(device)
    }

    pub(crate) fn set_speed(&mut self, id: u64, speed: nikgob_view::SpeedVariant, keep_timbre: bool) {
        if let Some(n) = self.next.as_mut().filter(|n| n.id == id) {
            n.speed = speed;
            n.keep_timbre = keep_timbre;
        }
        self.inner.set_speed(id, speed, keep_timbre);
    }

    pub(crate) fn set_gain(&mut self, id: u64, gain_db: f32) {
        if let Some(n) = self.next.as_mut().filter(|n| n.id == id) {
            n.gain_db = gain_db;
        }
        self.inner.set_gain(id, gain_db);
    }

    /// The engine reported item `id` started (the next one took over),
    /// ended or failed: it no longer holds it as the next item.
    pub(crate) fn let_go(&mut self, id: u64) {
        if self.next.as_ref().is_some_and(|n| n.id == id) {
            self.next = None;
            self.next_source = None;
        }
    }

    /// The engine holds item `id` as the next item.
    pub(crate) fn holds_next(&self, id: u64) -> bool {
        self.next.as_ref().is_some_and(|n| n.id == id)
    }

    /// Queue entry id currently held as the preloaded next item, if any.
    pub(crate) fn next_id(&self) -> Option<u64> {
        self.next.as_ref().map(|n| n.id)
    }

    /// Updates pre-attached stems on the preloaded next item when its entry id
    /// matches `id`, hot-attaching or detaching in place via `inner.attach_stems`
    /// / `inner.detach_stems` so a gapless transition already in flight is never
    /// torn down or reopened by a duplicate `set_next` call.
    pub(crate) fn set_next_stems(&mut self, id: u64, stems: Option<crate::PlayStems>) {
        let Some(cur) = self.next.as_mut().filter(|n| n.id == id) else {
            return;
        };
        if cur.stems == stems {
            return;
        }
        cur.stems = stems.clone();
        match stems {
            Some(s) => self.inner.attach_stems(id, s.inst, s.vocals),
            None => self.inner.detach_stems(id),
        }
    }

    /// Clears pre-attached stems from whichever item is currently preloaded as
    /// `next`, if it had stems attached.
    pub(crate) fn clear_next_stems(&mut self) {
        if let Some(id) = self.next.as_ref().filter(|n| n.stems.is_some()).map(|n| n.id) {
            self.set_next_stems(id, None);
        }
    }

    /// What the engine holds as the next item, as far as it was told.
    #[cfg(test)]
    pub(crate) fn next(&self) -> Option<&PlayRequest> {
        self.next.as_ref()
    }
}

impl Deref for Engine {
    type Target = dyn Playback;

    fn deref(&self) -> &Self::Target {
        &*self.inner
    }
}

impl DerefMut for Engine {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut *self.inner
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;
    use crate::PlaySource;

    /// Counts what reaches the engine.
    #[derive(Clone, Default)]
    struct Calls(Arc<Mutex<Vec<String>>>);

    impl Calls {
        fn take(&self) -> Vec<String> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    impl Playback for Calls {
        fn play(&mut self, item: PlayRequest) {
            self.0.lock().unwrap().push(format!("play {}", item.id));
        }
        fn set_next(&mut self, item: Option<PlayRequest>) {
            self.0.lock().unwrap().push(match item {
                Some(i) => format!("next {}", i.id),
                None => "next none".into(),
            });
        }
        fn pause(&mut self) {}
        fn resume(&mut self) {}
        fn stop(&mut self) {}
        fn seek(&mut self, _: Duration) {
            self.0.lock().unwrap().push("seek".into());
        }
        fn set_volume(&mut self, _: f32) {}
        fn position(&self) -> Duration {
            Duration::ZERO
        }
        fn attach_stems(&mut self, id: u64, _: PathBuf, _: PathBuf) {
            self.0.lock().unwrap().push(format!("attach {id}"));
        }
        fn detach_stems(&mut self, id: u64) {
            self.0.lock().unwrap().push(format!("detach {id}"));
        }
    }

    fn req(id: u64, file: &str) -> PlayRequest {
        PlayRequest {
            id,
            source: PlaySource::File(PathBuf::from(file)),
            gain_db: 0.0,
            duration: None,
            speed: nikgob_view::SpeedVariant::default(),
            keep_timbre: false,
            stems: None,
        }
    }

    #[test]
    fn clearing_an_empty_slot_never_reaches_playback() {
        let calls = Calls::default();
        let mut engine = Engine::new(Box::new(calls.clone()));
        engine.set_next(None);
        engine.set_next(Some(req(2, "b.flac")));
        engine.let_go(2);
        engine.set_next(None);
        assert_eq!(calls.take(), ["next 2"]);
    }

    #[test]
    fn the_same_next_item_is_handed_over_once() {
        let calls = Calls::default();
        let mut e = Engine::new(Box::new(calls.clone()));
        e.set_next(Some(req(2, "b.flac")));
        e.set_next(Some(req(2, "b.flac")));
        assert_eq!(calls.take(), ["next 2"]);
        // Another entry, or the same one from another file: handed over.
        e.set_next(Some(req(3, "b.flac")));
        e.set_next(Some(req(3, "c.flac")));
        assert_eq!(calls.take(), ["next 3", "next 3"]);
        // A speed the engine was told of already: nothing again; another
        // gain read since it was handed over: told by `set_gain`, the same.
        e.set_speed(3, nikgob_view::SpeedVariant::default(), true);
        e.set_gain(3, -4.0);
        let mut same = req(3, "c.flac");
        same.keep_timbre = true;
        same.gain_db = -4.0;
        e.set_next(Some(same.clone()));
        assert_eq!(calls.take(), Vec::<String>::new());
        // Cleared, it is handed over again; only the first clear reaches it.
        e.set_next(None);
        e.set_next(None);
        e.set_next(Some(same.clone()));
        assert_eq!(calls.take(), ["next none", "next 3"]);
        // Other calls go through untouched.
        e.seek(Duration::from_secs(1));
        assert_eq!(calls.take(), ["seek"]);
    }

    #[test]
    fn what_the_engine_lets_go_is_handed_over_again() {
        let calls = Calls::default();
        let mut e = Engine::new(Box::new(calls.clone()));
        let next = || Some(req(2, "b.flac"));
        // A new item plays: the engine dropped the prepared one.
        e.set_next(next());
        e.play(req(1, "a.flac"));
        e.set_next(next());
        // It took over (repeat-one hands the same entry over again), or
        // failed: again.
        e.let_go(2);
        e.set_next(next());
        // An event of another item changes nothing.
        e.let_go(7);
        e.set_next(next());
        // Stopped, or on another device.
        e.stop();
        e.set_next(next());
        e.set_device(None);
        e.set_next(next());
        assert_eq!(calls.take(), ["next 2", "play 1", "next 2", "next 2", "next 2", "next 2"]);
        assert!(e.next().is_some());
    }

    #[test]
    fn set_next_stems_routes_through_attach_and_detach_without_reopening_next() {
        let calls = Calls::default();
        let mut e = Engine::new(Box::new(calls.clone()));
        e.set_next(Some(req(4, "d.flac")));
        assert_eq!(calls.take(), ["next 4"]);

        let stems = crate::PlayStems::new(PathBuf::from("inst.opus"), PathBuf::from("voc.opus"));
        e.set_next_stems(4, Some(stems.clone()));
        // Duplicate attach with identical stems is a no-op.
        e.set_next_stems(4, Some(stems));
        // Wrong id is ignored.
        e.set_next_stems(99, None);
        // Detaching routes through detach_stems without calling set_next.
        e.clear_next_stems();
        e.clear_next_stems();

        assert_eq!(calls.take(), ["attach 4", "detach 4"]);
        assert!(e.next().is_some_and(|n| n.stems.is_none()));
    }
}
