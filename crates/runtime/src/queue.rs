//! The play queue: what plays now, what comes next, shuffle and repeat.
//!
//! Pure data, no I/O. Every item has a stable entry id so the UI can remove
//! or drag a specific occurrence of a track that appears twice.

use nikgob_core::model::TrackId;
use nikgob_view::{ListKind, ListShuffle, QueueOrigin, Repeat};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub track: TrackId,
}

#[derive(Debug, Default)]
pub struct Queue {
    /// Items in play order (shuffle reorders this list itself, keeping
    /// the original order to restore when shuffle goes off).
    items: Vec<Entry>,
    original: Vec<Entry>,
    /// Index of the current item.
    pos: Option<usize>,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub origin: QueueOrigin,
    next_id: u64,
    /// Bumped whenever the whole queue is replaced ([`Self::set`],
    /// [`Self::restore`]): a radio knows its queue is gone.
    generation: u64,
    /// Edits within a generation, including reorders that preserve the cursor.
    revision: u64,
    /// The kind of the list the queue holds (an album, a playlist, a mix),
    /// none for a radio, a search, the library's own lists: the shuffle
    /// button pressed while it plays sets the rule of that kind.
    kind: Option<ListKind>,
    /// The kind [`Self::new_list`] was told, taken by the queue that
    /// replaces this one next.
    next_kind: Option<ListKind>,
}

/// A queue as saved between runs (entry ids are not kept: they are only
/// meaningful within one run).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    /// Tracks in play order.
    pub items: Vec<TrackId>,
    /// The order to go back to when shuffle goes off, as indices into `items`.
    pub original: Vec<usize>,
    pub pos: Option<usize>,
    pub shuffle: bool,
    /// 0 off, 1 all, 2 one.
    pub repeat: u8,
    pub context: Option<String>,
    #[serde(default)]
    pub origin: Option<QueueOrigin>,
    /// [`Queue::list_kind`].
    pub kind: Option<ListKind>,
}

impl Queue {
    pub fn snapshot(&self) -> Snapshot {
        // Where each entry is, looked up once each (not a scan per entry).
        let at: std::collections::HashMap<u64, usize> =
            self.items.iter().enumerate().map(|(i, e)| (e.id, i)).collect();
        let original = self.original.iter().filter_map(|o| at.get(&o.id).copied()).collect();
        Snapshot {
            items: self.items.iter().map(|e| e.track).collect(),
            original,
            pos: self.pos,
            shuffle: self.shuffle,
            repeat: match self.repeat {
                Repeat::Off => 0,
                Repeat::All => 1,
                Repeat::One => 2,
            },
            context: self.origin.legacy_text(),
            origin: Some(self.origin.clone()),
            kind: self.kind,
        }
    }

    /// Replaces the queue with a saved one (fresh entry ids).
    pub fn restore(&mut self, s: &Snapshot) {
        self.items = s.items.iter().map(|&t| self.entry(t)).collect();
        let mut seen = vec![false; self.items.len()];
        let original: Vec<Entry> = s
            .original
            .iter()
            .filter_map(|&i| {
                let entry = self.items.get(i).copied()?;
                if seen[i] {
                    return None;
                }
                seen[i] = true;
                Some(entry)
            })
            .collect();
        // A damaged file (missing, out-of-range, or duplicate indices): fall
        // back to the play order so disabling shuffle can never introduce
        // duplicate entry ids.
        self.original = if original.len() == self.items.len() { original } else { self.items.clone() };
        self.pos = s.pos.filter(|&p| p < self.items.len());
        self.restore_modes(s);
        self.origin = s.origin.clone().unwrap_or_else(|| QueueOrigin::from_legacy(s.context.as_deref()));
        self.kind = s.kind;
        self.next_kind = None;
        self.revision += 1;
        self.generation += 1;
    }

    /// Only shuffle and repeat of a saved queue (they are the player's,
    /// kept even when the saved queue was empty).
    pub fn restore_modes(&mut self, s: &Snapshot) {
        self.shuffle = s.shuffle;
        self.repeat = match s.repeat {
            1 => Repeat::All,
            2 => Repeat::One,
            _ => Repeat::Off,
        };
    }

    /// See the field: changes when the queue is replaced.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Updates the queue origin label in place without advancing [`Self::generation`].
    pub fn set_origin(&mut self, origin: QueueOrigin) {
        self.revision += 1;
        self.origin = origin;
    }

    /// See the field: the kind of the list playing, if it has one.
    pub fn list_kind(&self) -> Option<ListKind> {
        self.kind
    }

    fn entry(&mut self, track: TrackId) -> Entry {
        self.revision += 1;
        self.next_id += 1;
        Entry {
            id: self.next_id,
            track,
        }
    }

    /// Replaces the queue and starts at `start`. With shuffle on, the
    /// starting track plays first and all the others follow shuffled
    /// (shuffle stays as it was: a new queue never turns it off).
    pub fn set(&mut self, tracks: &[TrackId], start: usize, origin: QueueOrigin) {
        self.set_ordered(tracks, start, origin);
        if self.shuffle {
            self.shuffle_all_but_current();
        }
    }

    /// [`Self::set`] for a whole list the user did not start at a track:
    /// with shuffle on a random track starts, else the first one.
    pub fn set_from(&mut self, tracks: &[TrackId], start: Option<usize>, origin: QueueOrigin) {
        let start = match start {
            Some(s) => s,
            None if self.shuffle && !tracks.is_empty() => fastrand::usize(..tracks.len()),
            None => 0,
        };
        self.set(tracks, start, origin);
    }

    /// Replaces the queue keeping the given order even with shuffle on (a
    /// radio's picks are a path, not a list to shuffle). Shuffle itself
    /// stays on: turning it off and on again shuffles what is left.
    pub fn set_ordered(&mut self, tracks: &[TrackId], start: usize, origin: QueueOrigin) {
        let items: Vec<Entry> = tracks.iter().map(|&t| self.entry(t)).collect();
        self.original = items.clone();
        self.items = items;
        self.origin = origin;
        self.revision += 1;
        self.generation += 1;
        self.kind = self.next_kind.take();
        self.pos = (!self.items.is_empty()).then(|| start.min(self.items.len() - 1));
    }

    /// A new list is about to replace the queue (an album, a playlist, a
    /// mix, a radio, a search result): shuffle turns on or off as `rule`
    /// says for its `kind`, or stays as the button is. The queue set next
    /// is of that kind.
    pub fn new_list(&mut self, rule: ListShuffle, kind: Option<ListKind>) {
        self.shuffle = rule.apply(self.shuffle);
        self.next_kind = kind;
    }

    /// Replaces the queue with a radio's picks (a radio, the daylist):
    /// in their order ([`Self::set_ordered`]), or with `shuffled`
    /// («Перемешивать радио и автовоспроизведение») and shuffle on as a
    /// whole list under shuffle ([`Self::set_from`]).
    pub fn set_path(&mut self, tracks: &[TrackId], origin: QueueOrigin, shuffled: bool) {
        if shuffled && self.shuffle {
            self.set_from(tracks, None, origin);
        } else {
            self.set_ordered(tracks, 0, origin);
        }
    }

    /// More picks of a radio or autoplay: at the end in their order, or
    /// with `shuffled` and shuffle on among the upcoming ones
    /// ([`Self::enqueue_shuffled`]). The new entries, in the given order.
    pub fn enqueue_path(&mut self, tracks: &[TrackId], shuffled: bool) -> Vec<Entry> {
        if shuffled {
            self.enqueue_shuffled(tracks)
        } else {
            self.enqueue(tracks)
        }
    }

    /// Every entry in the order the queue was started with (what shuffle
    /// off goes back to), whatever the play order is now.
    pub fn context_order(&self) -> &[Entry] {
        &self.original
    }

    /// Every entry of `from` plays `to` instead (the track was merged into
    /// another one). Returns whether any did.
    pub fn retarget(&mut self, from: TrackId, to: TrackId) -> bool {
        let mut any = false;
        for e in self.items.iter_mut().chain(self.original.iter_mut()) {
            if e.track == from {
                e.track = to;
                any = true;
            }
        }
        self.revision += u64::from(any);
        any
    }

    pub fn current(&self) -> Option<Entry> {
        self.pos.and_then(|p| self.items.get(p).copied())
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Items after the current one, in play order.
    pub fn upcoming(&self) -> &[Entry] {
        match self.pos {
            Some(p) => &self.items[(p + 1).min(self.items.len())..],
            None => &self.items,
        }
    }

    /// Items before the current one, in play order: what has played (or
    /// was skipped past) and what "previous" goes back to.
    pub fn history(&self) -> &[Entry] {
        match self.pos {
            Some(p) => &self.items[..p.min(self.items.len())],
            None => &[],
        }
    }

    /// Index of the entry that plays after the current item when it ends by itself.
    fn auto_next_index(&self) -> Option<usize> {
        let p = self.pos?;
        match self.repeat {
            Repeat::One => (p < self.items.len()).then_some(p),
            Repeat::All if p + 1 >= self.items.len() => (!self.items.is_empty()).then_some(0),
            _ => (p + 1 < self.items.len()).then_some(p + 1),
        }
    }

    /// What plays after the current item when it ends by itself.
    pub fn peek_auto_next(&self) -> Option<Entry> {
        self.auto_next_index().and_then(|i| self.items.get(i).copied())
    }

    /// The `n` entries at most that come after the current one, for what is
    /// done ahead of them: the next one, then the ones after it (with repeat
    /// on, past the end from the first one, each once and never the current
    /// one again). With repeat one these are the ones «Дальше» goes to, not
    /// the current one again. None while nothing is current.
    pub fn ahead(&self, n: usize) -> Vec<Entry> {
        if self.pos.is_none() {
            return Vec::new();
        }
        let mut out: Vec<Entry> = self.upcoming().iter().take(n).copied().collect();
        if self.repeat != Repeat::Off {
            out.extend(self.history().iter().take(n - out.len()).copied());
        }
        out
    }

    /// Moves on when the current item ends by itself (respects repeat one).
    pub fn advance_auto(&mut self) -> Option<Entry> {
        self.pos = self.auto_next_index();
        self.current()
    }

    /// The user pressed "next": repeat-one does not hold it back.
    pub fn skip_forward(&mut self) -> Option<Entry> {
        let p = self.pos?;
        if p + 1 < self.items.len() {
            self.pos = Some(p + 1);
        } else if self.repeat != Repeat::Off && !self.items.is_empty() {
            self.pos = Some(0);
        } else {
            return None;
        }
        self.current()
    }

    /// The user pressed "previous": with repeat on (the queue or one track)
    /// the first entry goes back to the last, as "next" goes from the last
    /// to the first; with repeat off it stays on the first.
    pub fn previous(&mut self) -> Option<Entry> {
        let p = self.pos?;
        if p > 0 {
            self.pos = Some(p - 1);
        } else if self.repeat != Repeat::Off && !self.items.is_empty() {
            self.pos = Some(self.items.len() - 1);
        }
        self.current()
    }

    /// Jumps to an entry anywhere in the queue.
    pub fn jump(&mut self, entry: u64) -> Option<Entry> {
        self.pos = Some(self.items.iter().position(|e| e.id == entry)?);
        self.current()
    }

    /// Adds the tracks at the end. The new entries, in the given order.
    pub fn enqueue(&mut self, tracks: &[TrackId]) -> Vec<Entry> {
        let first_new = self.items.len();
        let entries: Vec<Entry> = tracks.iter().map(|&t| self.entry(t)).collect();
        self.items.extend(entries.iter().copied());
        self.original.extend(entries.iter().copied());
        // Nothing is current (empty queue, or it has played out): the first
        // added track becomes current, not a track that already played.
        if self.pos.is_none() && self.items.len() > first_new {
            self.pos = Some(first_new);
        }
        entries
    }

    /// More of the list the queue plays (the rest of an album's tracklist):
    /// at the end with shuffle off, each at a random place among the
    /// upcoming ones with shuffle on. Shuffle off brings them back at the
    /// end in the given order. The new entries, in the given order.
    pub fn enqueue_shuffled(&mut self, tracks: &[TrackId]) -> Vec<Entry> {
        if !self.shuffle {
            return self.enqueue(tracks);
        }
        let entries: Vec<Entry> = tracks.iter().map(|&t| self.entry(t)).collect();
        self.original.extend(entries.iter().copied());
        match self.pos {
            Some(p) => {
                for &e in &entries {
                    let at = fastrand::usize(p + 1..=self.items.len());
                    self.items.insert(at, e);
                }
            }
            None => {
                let first_new = self.items.len();
                let mut shuffled = entries.clone();
                fastrand::shuffle(&mut shuffled);
                self.items.extend(shuffled);
                if self.items.len() > first_new {
                    self.pos = Some(first_new);
                }
            }
        }
        entries
    }

    pub fn play_next(&mut self, tracks: &[TrackId]) {
        let at = self.pos.map_or(0, |p| p + 1);
        let entries: Vec<Entry> = tracks.iter().map(|&t| self.entry(t)).collect();
        let oat = self
            .current()
            .and_then(|c| self.original.iter().position(|e| e.id == c.id))
            .map_or(0, |p| p + 1);
        self.items.splice(at..at, entries.iter().copied());
        self.original.splice(oat..oat, entries);
        if self.pos.is_none() && !self.items.is_empty() {
            self.pos = Some(0);
        }
    }

    /// Removes an upcoming (or any non-current) entry.
    pub fn remove(&mut self, entry: u64) -> bool {
        let Some(i) = self.items.iter().position(|e| e.id == entry) else {
            return false;
        };
        if Some(i) == self.pos {
            return false;
        }
        self.revision += 1;
        self.items.remove(i);
        self.original.retain(|e| e.id != entry);
        if let Some(p) = self.pos
            && i < p
        {
            self.pos = Some(p - 1);
        }
        true
    }

    /// Moves `entry` right after (or before) `anchor`, anywhere in the queue:
    /// a played track can go back among the upcoming ones, the current track
    /// can move to a new position without interrupting playback, and the other
    /// way round.
    pub fn move_next_to(&mut self, entry: u64, anchor: u64, after: bool) -> bool {
        let current = self.current().map(|c| c.id);
        if entry == anchor {
            return false;
        }
        let Some(i) = self.items.iter().position(|e| e.id == entry) else {
            return false;
        };
        if !self.items.iter().any(|e| e.id == anchor) {
            return false;
        }
        self.revision += 1;
        let e = self.items.remove(i);
        let j = self.items.iter().position(|e| e.id == anchor).unwrap_or(self.items.len());
        self.items.insert(if after { j + 1 } else { j }, e);
        self.pos = current.and_then(|c| self.items.iter().position(|e| e.id == c));
        if !self.shuffle {
            // `original` is the order shuffle-off restores: keep the edit.
            self.original.clone_from(&self.items);
        } else if let Some(i) = self.original.iter().position(|e| e.id == entry) {
            // Shuffled: the order shuffle-off restores keeps the entry next
            // to the same anchor (a track put right after the current one
            // still comes right after it).
            let e = self.original.remove(i);
            let at = match self.original.iter().position(|o| o.id == anchor) {
                Some(j) if after => j + 1,
                Some(j) => j,
                None => i.min(self.original.len()),
            };
            self.original.insert(at, e);
        }
        true
    }

    /// Drops everything except the current item.
    pub fn clear_upcoming(&mut self) {
        self.revision += 1;
        match self.current() {
            Some(c) => {
                self.items = vec![c];
                self.original = vec![c];
                self.pos = Some(0);
            }
            None => {
                self.items.clear();
                self.original.clear();
            }
        }
    }

    /// Replaces the queue with only its current entry (preserving its entry id
    /// so active playback continues seamlessly), sets `origin`, applies any
    /// pending `next_kind`, and advances [`Self::generation`]. Returns `false`
    /// if nothing is current.
    pub fn replace_keeping_current(&mut self, origin: QueueOrigin) -> bool {
        let Some(c) = self.current() else {
            return false;
        };
        self.items = vec![c];
        self.original = vec![c];
        self.pos = Some(0);
        self.origin = origin;
        self.kind = self.next_kind.take();
        self.revision += 1;
        self.generation += 1;
        true
    }

    /// Puts back what [`Self::clear_upcoming`] took out (fresh entry ids):
    /// `before` ahead of the current item, `after` behind it, each in its
    /// order; the current item keeps its entry. With nothing current they
    /// are the whole queue again.
    pub fn restore_around(&mut self, before: &[TrackId], after: &[TrackId]) {
        let b: Vec<Entry> = before.iter().map(|&t| self.entry(t)).collect();
        let a: Vec<Entry> = after.iter().map(|&t| self.entry(t)).collect();
        match self.current() {
            Some(c) => {
                let p = self.pos.unwrap_or(0);
                self.items.splice(p..p, b.iter().copied());
                let p = p + b.len();
                self.pos = Some(p);
                self.items.splice(p + 1..p + 1, a.iter().copied());
                let o = self.original.iter().position(|e| e.id == c.id).unwrap_or(0);
                self.original.splice(o..o, b.iter().copied());
                let o = (o + b.len() + 1).min(self.original.len());
                self.original.splice(o..o, a);
            }
            None => {
                self.items.extend(b.iter().chain(&a).copied());
                self.original.extend(b.into_iter().chain(a));
            }
        }
    }

    /// Shuffle on: what plays now comes first, every other track of the
    /// list (the ones before it too) follows shuffled. Off: the order the
    /// queue was started with comes back, the current track stays current
    /// and "next" goes on from its place in that order.
    pub fn set_shuffle(&mut self, on: bool) {
        if on == self.shuffle {
            return;
        }
        self.revision += 1;
        self.shuffle = on;
        if on {
            self.shuffle_all_but_current();
        } else {
            let cur = self.current();
            self.items = self.original.clone();
            self.pos = cur.and_then(|c| self.items.iter().position(|e| e.id == c.id));
        }
    }

    /// A new queue under shuffle: the starting item moves to the front so
    /// it plays first, all the others follow shuffled.
    fn shuffle_all_but_current(&mut self) {
        let cur = self.current();
        let mut rest: Vec<Entry> = self
            .items
            .iter()
            .copied()
            .filter(|e| Some(e.id) != cur.map(|c| c.id))
            .collect();
        fastrand::shuffle(&mut rest);
        self.items = cur.into_iter().chain(rest).collect();
        self.pos = cur.map(|_| 0);
    }

    pub fn tracks(&self) -> Vec<TrackId> {
        self.items.iter().map(|e| e.track).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(n: usize) -> Vec<TrackId> {
        (0..n).map(|_| TrackId::new()).collect()
    }

    #[test]
    fn plays_through_and_stops() {
        let t = ids(3);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        assert_eq!(q.current().map(|e| e.track), Some(t[0]));
        assert_eq!(q.advance_auto().map(|e| e.track), Some(t[1]));
        assert_eq!(q.advance_auto().map(|e| e.track), Some(t[2]));
        assert_eq!(q.advance_auto(), None);
    }

    #[test]
    fn repeat_modes() {
        let t = ids(2);
        let mut q = Queue::default();
        q.set(&t, 1, QueueOrigin::None);
        q.repeat = Repeat::All;
        assert_eq!(q.advance_auto().map(|e| e.track), Some(t[0]));
        q.repeat = Repeat::One;
        assert_eq!(q.advance_auto().map(|e| e.track), Some(t[0]));
        // Pressing next skips even with repeat one.
        assert_eq!(q.skip_forward().map(|e| e.track), Some(t[1]));
    }

    /// Next and previous go round the queue's ends with either repeat on,
    /// and stop at them with repeat off.
    #[test]
    fn next_and_previous_go_round_with_repeat_on() {
        let t = ids(3);
        let mut q = Queue::default();
        for repeat in [Repeat::All, Repeat::One] {
            q.repeat = repeat;
            q.set(&t, 2, QueueOrigin::None);
            assert_eq!(q.skip_forward().map(|e| e.track), Some(t[0]), "{repeat:?}: the last goes to the first");
            assert_eq!(q.previous().map(|e| e.track), Some(t[2]), "{repeat:?}: the first goes back to the last");
        }
        q.repeat = Repeat::Off;
        q.set(&t, 2, QueueOrigin::None);
        assert_eq!(q.skip_forward(), None, "off: the end is the end");
        q.set(&t, 0, QueueOrigin::None);
        assert_eq!(q.previous().map(|e| e.track), Some(t[0]), "off: the first stays");
    }

    /// What is done ahead looks at the entries that really come next: with
    /// repeat one not the current one again but the ones after it.
    #[test]
    fn ahead_is_what_comes_after_the_current_one() {
        let t = ids(4);
        let mut q = Queue::default();
        q.set(&t, 1, QueueOrigin::None);
        let tracks = |q: &Queue| q.ahead(2).iter().map(|e| e.track).collect::<Vec<_>>();
        assert_eq!(tracks(&q), [t[2], t[3]]);
        q.repeat = Repeat::One;
        assert_eq!(tracks(&q), [t[2], t[3]], "not the current one again");
        q.set(&t, 3, QueueOrigin::None);
        q.repeat = Repeat::All;
        assert_eq!(tracks(&q), [t[0], t[1]], "the first ones again past the end");
        q.repeat = Repeat::Off;
        assert!(q.ahead(2).is_empty());
    }

    /// With repeat all the entries ahead go on past the end from the first
    /// one, never the current one again nor any twice.
    #[test]
    fn ahead_with_repeat_all_fills_past_the_end() {
        let t = ids(3);
        let mut q = Queue::default();
        q.repeat = Repeat::All;
        let tracks = |q: &Queue, n: usize| q.ahead(n).iter().map(|e| e.track).collect::<Vec<_>>();
        q.set(&t, 1, QueueOrigin::None);
        assert_eq!(tracks(&q, 2), [t[2], t[0]], "the penultimate one");
        assert_eq!(tracks(&q, 5), [t[2], t[0]], "each once, not the current one");
        q.set(&t, 2, QueueOrigin::None);
        assert_eq!(tracks(&q, 2), [t[0], t[1]], "the last one");
        assert_eq!(tracks(&q, 5), [t[0], t[1]]);
        q.set(&t[..1], 0, QueueOrigin::None);
        assert!(q.ahead(2).is_empty(), "a single one is only itself");
    }

    #[test]
    fn shuffle_keeps_current_and_restores_order() {
        let t = ids(20);
        let mut q = Queue::default();
        q.set(&t, 5, QueueOrigin::None);
        q.set_shuffle(true);
        assert_eq!(q.current().map(|e| e.track), Some(t[5]));
        // The current track first, every other one of the list after it.
        assert!(q.history().is_empty());
        let mut rest: Vec<TrackId> = q.upcoming().iter().map(|e| e.track).collect();
        let mut others: Vec<TrackId> = t.iter().copied().filter(|&x| x != t[5]).collect();
        rest.sort();
        others.sort();
        assert_eq!(rest, others);
        q.set_shuffle(false);
        assert_eq!(q.current().map(|e| e.track), Some(t[5]));
        assert_eq!(q.tracks(), t);
    }

    #[test]
    fn manual_reorder_survives_shuffle_toggle() {
        let t = ids(4);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        let up: Vec<u64> = q.upcoming().iter().map(|e| e.id).collect();
        assert!(q.move_next_to(up[2], up[0], false)); // t3 first
        q.set_shuffle(true);
        q.set_shuffle(false);
        assert_eq!(q.tracks(), vec![t[0], t[3], t[1], t[2]]);
    }

    #[test]
    fn enqueue_after_the_queue_played_out_starts_with_the_new_track() {
        let t = ids(2);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        assert!(q.advance_auto().is_some());
        assert_eq!(q.advance_auto(), None);
        let extra = ids(1);
        q.enqueue(&extra);
        assert_eq!(q.current().map(|e| e.track), Some(extra[0]));
    }

    #[test]
    fn history_is_what_came_before_and_jumping_back_works() {
        let t = ids(4);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        assert!(q.history().is_empty());
        q.advance_auto();
        q.skip_forward();
        let back: Vec<TrackId> = q.history().iter().map(|e| e.track).collect();
        assert_eq!(back, vec![t[0], t[1]]);
        let first = q.history()[0].id;
        assert_eq!(q.jump(first).map(|e| e.track), Some(t[0]));
        assert!(q.history().is_empty());
        assert_eq!(q.upcoming().len(), 3);
        // Played out: nothing is current, so nothing is "before" it.
        q.set(&t, 3, QueueOrigin::None);
        assert_eq!(q.history().len(), 3);
        assert_eq!(q.advance_auto(), None);
        assert!(q.history().is_empty());
    }

    #[test]
    fn played_tracks_can_be_moved_and_removed_like_upcoming_ones() {
        let t = ids(5);
        let mut q = Queue::default();
        q.set(&t, 2, QueueOrigin::None);
        let all: Vec<u64> = q.history().iter().chain(q.current().iter()).chain(q.upcoming()).map(|e| e.id).collect();
        let cur = all[2];
        // A played track back after the current one: it plays next.
        assert!(q.move_next_to(all[0], cur, true));
        assert_eq!(q.current().map(|e| e.id), Some(cur));
        assert_eq!(q.history().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[1]]);
        assert_eq!(q.upcoming()[0].track, t[0]);
        // An upcoming one into the history, before the current.
        assert!(q.move_next_to(all[4], cur, false));
        assert_eq!(q.history().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[1], t[4]]);
        assert_eq!(q.current().map(|e| e.track), Some(t[2]));
        // Reorder inside the history, then drop one of it.
        assert!(q.move_next_to(all[4], all[1], false));
        assert_eq!(q.history().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[4], t[1]]);
        assert!(q.remove(all[1]));
        assert_eq!(q.history().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[4]]);
        assert_eq!(q.current().map(|e| e.id), Some(cur));
        // Moving an item onto itself is a no-op.
        assert!(!q.move_next_to(cur, cur, false));
        assert!(!q.move_next_to(all[4], all[4], true));
    }

    #[test]
    fn current_track_can_move_without_interrupting_playback() {
        let t = ids(5);
        let mut q = Queue::default();
        q.set(&t, 1, QueueOrigin::None);
        // Initial: history=[t0], current=t1, upcoming=[t2, t3, t4]
        let all: Vec<u64> = q.history().iter().chain(q.current().iter()).chain(q.upcoming()).map(|e| e.id).collect();
        let cur = all[1];
        // Drag current track down past t3 (after all[3]).
        assert!(q.move_next_to(cur, all[3], true));
        assert_eq!(q.current().map(|e| e.id), Some(cur), "current track stays playing");
        assert_eq!(q.current().map(|e| e.track), Some(t[1]));
        assert_eq!(q.history().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[0], t[2], t[3]]);
        assert_eq!(q.upcoming().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[4]]);
        // Drag current track back up before t0 (before all[0]).
        assert!(q.move_next_to(cur, all[0], false));
        assert_eq!(q.current().map(|e| e.id), Some(cur));
        assert!(q.history().is_empty());
        assert_eq!(q.upcoming().iter().map(|e| e.track).collect::<Vec<_>>(), vec![t[0], t[2], t[3], t[4]]);
        // Advancing plays the track immediately after its new position (t0).
        let next = q.advance_auto().expect("next track after moved current");
        assert_eq!(next.track, t[0]);
    }

    #[test]
    fn a_saved_queue_comes_back_the_same() {
        let t = ids(5);
        let mut q = Queue::default();
        q.set(&t, 2, QueueOrigin::Album("Альбом".into()));
        q.set_shuffle(true);
        q.repeat = Repeat::All;
        let saved = q.snapshot();
        let json = serde_json::to_string(&saved).unwrap();
        let mut back = Queue::default();
        back.restore(&serde_json::from_str(&json).unwrap());
        assert_eq!(back.snapshot(), saved);
        assert_eq!(back.origin, QueueOrigin::Album("Альбом".into()));
        assert_eq!(back.current().map(|e| e.track), q.current().map(|e| e.track));
        back.set_shuffle(false);
        q.set_shuffle(false);
        assert_eq!(back.tracks(), q.tracks());

        // Legacy session.json without `origin` parses `context`.
        let legacy = serde_json::json!({
            "items": t,
            "original": [0, 1, 2, 3, 4],
            "pos": 0,
            "shuffle": false,
            "repeat": 0,
            "context": "альбома «Группа крови»"
        });
        let legacy_snap: Snapshot = serde_json::from_value(legacy).unwrap();
        back.restore(&legacy_snap);
        assert_eq!(back.origin, QueueOrigin::Album("Группа крови".into()));

        // A session saved with a removed/unknown `QueueOrigin` variant still loads cleanly.
        let obsolete = serde_json::json!({
            "items": t,
            "original": [0, 1, 2, 3, 4],
            "pos": 1,
            "shuffle": false,
            "repeat": 0,
            "context": "Track A → Track B",
            "origin": { "RemovedOrigin": { "from": "Track A", "to": "Track B" } }
        });
        let obsolete_snap: Snapshot = serde_json::from_value(obsolete).unwrap();
        back.restore(&obsolete_snap);
        assert_eq!(back.origin, QueueOrigin::None);
        assert_eq!(back.current().map(|e| e.track), Some(t[1]));
    }

    /// A long shuffled queue saves in time linear in its length (it is
    /// saved every few seconds on the player's thread) and comes back whole.
    #[test]
    fn a_long_queue_snapshots_quickly() {
        let t = ids(50_000);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        q.set_shuffle(true);
        let started = std::time::Instant::now();
        let saved = q.snapshot();
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "{:?}", started.elapsed());
        assert_eq!(saved.original.len(), t.len());
        let mut back = Queue::default();
        back.restore(&saved);
        back.set_shuffle(false);
        assert_eq!(back.tracks(), t);
    }

    fn tracks_of(list: &[Entry]) -> Vec<TrackId> {
        list.iter().map(|e| e.track).collect()
    }

    /// The same tracks, in any order.
    fn same_tracks(a: &[TrackId], b: &[TrackId]) -> bool {
        a.len() == b.len() && a.iter().all(|x| b.contains(x))
    }

    fn entry_of(q: &Queue, t: TrackId) -> u64 {
        q.history().iter().chain(q.current().iter()).chain(q.upcoming()).find(|e| e.track == t).unwrap().id
    }

    #[test]
    fn a_new_queue_keeps_shuffle_on_and_plays_shuffled_from_the_picked_track() {
        let t = ids(30);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set(&t, 7, QueueOrigin::Album("Альбом".into()));
        assert!(q.shuffle);
        assert_eq!(q.current().map(|e| e.track), Some(t[7]));
        assert!(q.history().is_empty());
        let others: Vec<TrackId> = t.iter().copied().filter(|&x| x != t[7]).collect();
        let up = tracks_of(q.upcoming());
        assert!(same_tracks(&up, &others));
        assert_ne!(up, others, "the rest is shuffled");
        // Another list after it: shuffle is still on.
        let u = ids(5);
        q.set(&u, 0, QueueOrigin::Playlist("Плейлист".into()));
        assert!(q.shuffle);
        assert_eq!(q.current().map(|e| e.track), Some(u[0]));
        assert!(same_tracks(&q.tracks(), &u));
    }

    #[test]
    fn a_whole_list_starts_anywhere_under_shuffle_and_at_the_first_track_without() {
        let t = ids(12);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set_from(&t, None, QueueOrigin::None);
        let cur = q.current().map(|e| e.track).unwrap();
        assert!(t.contains(&cur));
        assert!(q.history().is_empty());
        assert!(same_tracks(&q.tracks(), &t));
        // A picked track starts even under shuffle.
        q.set_from(&t, Some(4), QueueOrigin::None);
        assert_eq!(q.current().map(|e| e.track), Some(t[4]));
        q.set_shuffle(false);
        q.set_from(&t, None, QueueOrigin::None);
        assert_eq!(q.current().map(|e| e.track), Some(t[0]));
        assert_eq!(q.tracks(), t);
    }

    #[test]
    fn shuffle_off_goes_on_from_the_current_tracks_place_in_the_list() {
        let t = ids(10);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set(&t, 0, QueueOrigin::None);
        let seventh = entry_of(&q, t[6]);
        q.jump(seventh);
        q.set_shuffle(false);
        assert!(!q.shuffle);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current().map(|e| e.id), Some(seventh));
        assert_eq!(q.skip_forward().map(|e| e.track), Some(t[7]));
        assert_eq!(q.history().len(), 7);
    }

    #[test]
    fn hand_added_tracks_keep_their_place_when_shuffle_goes_off() {
        let t = ids(10);
        let (next, last) = (ids(1), ids(1));
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set(&t, 0, QueueOrigin::None);
        q.jump(entry_of(&q, t[4]));
        q.play_next(&next);
        q.enqueue(&last);
        assert_eq!(q.upcoming().first().map(|e| e.track), Some(next[0]));
        assert_eq!(q.upcoming().last().map(|e| e.track), Some(last[0]));
        q.set_shuffle(false);
        let mut want = t[..5].to_vec();
        want.push(next[0]);
        want.extend_from_slice(&t[5..]);
        want.push(last[0]);
        assert_eq!(q.tracks(), want);
        assert_eq!(q.current().map(|e| e.track), Some(t[4]));
        assert_eq!(q.skip_forward().map(|e| e.track), Some(next[0]));
    }

    #[test]
    fn shuffle_on_mid_list_puts_the_current_first_and_shuffles_all_the_others() {
        let t = ids(30);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        for _ in 0..5 {
            q.skip_forward();
        }
        q.set_shuffle(true);
        assert!(q.history().is_empty(), "the current track comes first");
        assert_eq!(q.current().map(|e| e.track), Some(t[5]));
        let up = tracks_of(q.upcoming());
        let others: Vec<TrackId> = t[..5].iter().chain(&t[6..]).copied().collect();
        assert!(same_tracks(&up, &others), "the ones before it too");
        assert_ne!(up, others, "the rest is shuffled");
        q.set_shuffle(false);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current().map(|e| e.track), Some(t[5]));
    }

    #[test]
    fn a_continuation_after_the_end_keeps_its_order_through_shuffle_off() {
        let t = ids(10);
        let more = ids(5);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set(&t, 0, QueueOrigin::None);
        // Autoplay / a radio goes on after the list.
        q.enqueue(&more);
        let up = tracks_of(q.upcoming());
        assert_eq!(up[up.len() - 5..].to_vec(), more);
        q.jump(entry_of(&q, more[2]));
        q.set_shuffle(false);
        let mut want = t.clone();
        want.extend_from_slice(&more);
        assert_eq!(q.tracks(), want);
        assert_eq!(q.current().map(|e| e.track), Some(more[2]));
        assert_eq!(q.skip_forward().map(|e| e.track), Some(more[3]));
    }

    #[test]
    fn a_radio_keeps_its_order_under_shuffle_and_so_does_what_joins_it() {
        let r = ids(6);
        let new = ids(1);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set_ordered(&r, 0, QueueOrigin::Custom("радио".into()));
        assert!(q.shuffle);
        assert_eq!(q.tracks(), r);
        // New music spliced in after the third pick.
        q.enqueue(&new);
        let entry = q.upcoming().last().unwrap().id;
        let anchor = entry_of(&q, r[2]);
        assert!(q.move_next_to(entry, anchor, true));
        let want = vec![r[0], r[1], r[2], new[0], r[3], r[4], r[5]];
        assert_eq!(q.tracks(), want);
        q.set_shuffle(false);
        assert_eq!(q.tracks(), want);
        // The order the queue started with, the splice in it.
        assert_eq!(tracks_of(q.context_order()), want);
    }

    #[test]
    fn the_rest_of_an_album_joins_the_shuffled_rest() {
        let t = ids(10);
        let more = ids(5);
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.set(&t, 3, QueueOrigin::None);
        q.enqueue_shuffled(&more);
        assert_eq!(q.len(), 15);
        assert_eq!(q.current().map(|e| e.track), Some(t[3]));
        assert!(more.iter().all(|m| q.upcoming().iter().any(|e| e.track == *m)));
        q.set_shuffle(false);
        let mut want = t.clone();
        want.extend_from_slice(&more);
        assert_eq!(q.tracks(), want);
        assert_eq!(q.current().map(|e| e.track), Some(t[3]));
        // Without shuffle they simply come at the end.
        let extra = ids(2);
        q.enqueue_shuffled(&extra);
        want.extend_from_slice(&extra);
        assert_eq!(q.tracks(), want);
    }

    #[test]
    fn shuffle_and_repeat_come_back_without_a_saved_queue() {
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.repeat = Repeat::All;
        let saved = q.snapshot();
        assert!(saved.items.is_empty());
        let mut back = Queue::default();
        back.restore_modes(&saved);
        assert!(back.shuffle);
        assert_eq!(back.repeat, Repeat::All);
    }

    #[test]
    fn the_queue_knows_the_kind_of_its_list_until_another_replaces_it() {
        let t = ids(5);
        let mut q = Queue::default();
        q.new_list(ListShuffle::InOrder, Some(ListKind::OwnPlaylist));
        q.set_from(&t, None, QueueOrigin::None);
        assert_eq!(q.list_kind(), Some(ListKind::OwnPlaylist));
        // Edits of the queue keep it.
        q.enqueue(&ids(2));
        q.set_shuffle(true);
        assert_eq!(q.list_kind(), Some(ListKind::OwnPlaylist));
        // Kept between runs.
        let saved = q.snapshot();
        let mut back = Queue::default();
        back.restore(&saved);
        assert_eq!(back.list_kind(), Some(ListKind::OwnPlaylist));
        // A radio (no kind) replaces it.
        q.new_list(ListShuffle::Button, None);
        q.set_ordered(&t, 0, QueueOrigin::None);
        assert_eq!(q.list_kind(), None);
        // A queue set without a new list has no kind either.
        q.new_list(ListShuffle::Button, Some(ListKind::Album));
        q.set_from(&t, None, QueueOrigin::None);
        q.set(&t, 0, QueueOrigin::None);
        assert_eq!(q.list_kind(), None);
    }

    #[test]
    fn a_new_list_shuffles_as_its_kind_says() {
        let t = ids(30);
        // «По кнопке»: on stays on.
        let mut q = Queue::default();
        q.set_shuffle(true);
        q.new_list(ListShuffle::Button, None);
        q.set_from(&t, None, QueueOrigin::None);
        assert!(q.shuffle);
        assert!(same_tracks(&q.tracks(), &t));
        // «По порядку»: shuffle goes off and the list plays from its first track.
        q.new_list(ListShuffle::InOrder, None);
        q.set_from(&t, None, QueueOrigin::None);
        assert!(!q.shuffle);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current().map(|e| e.track), Some(t[0]));
        // «По кнопке» with the button off: in order too.
        q.new_list(ListShuffle::Button, None);
        q.set_from(&t, Some(4), QueueOrigin::None);
        assert!(!q.shuffle);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current().map(|e| e.track), Some(t[4]));
        // «Вперемешку»: on, whatever the button was; a picked track first.
        q.new_list(ListShuffle::Shuffled, None);
        q.set_from(&t, Some(7), QueueOrigin::None);
        assert!(q.shuffle);
        assert_eq!(q.current().map(|e| e.track), Some(t[7]));
        assert!(same_tracks(&q.tracks(), &t));
        assert_ne!(q.tracks(), t, "the list is shuffled");
        // «Перемешать» on a list played in order (as `play_list` does).
        q.new_list(ListShuffle::InOrder, None);
        q.shuffle = true;
        q.set_from(&t, None, QueueOrigin::None);
        assert!(q.shuffle);
        assert!(same_tracks(&q.tracks(), &t));
        // Turned off by hand, the list's order comes back.
        let cur = q.current().unwrap();
        q.set_shuffle(false);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current(), Some(cur));
        q.new_list(ListShuffle::Shuffled, None);
        q.set(&t, 3, QueueOrigin::None);
        q.set_shuffle(false);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.current().map(|e| e.track), Some(t[3]));
    }

    #[test]
    fn radio_picks_are_shuffled_only_with_the_setting() {
        let r = ids(30);
        let more = ids(5);
        let mut q = Queue::default();
        q.set_shuffle(true);
        // Off (the default): the picks and what joins them keep their order.
        q.set_path(&r, QueueOrigin::Custom("радио".into()), false);
        assert!(q.shuffle);
        assert_eq!(q.tracks(), r);
        let added = q.enqueue_path(&more, false);
        assert_eq!(tracks_of(&added), more);
        let up = tracks_of(q.upcoming());
        assert_eq!(up[up.len() - 5..].to_vec(), more);
        // On: the picks play shuffled, the order they came in is kept for
        // shuffle off.
        q.set_path(&r, QueueOrigin::Custom("радио".into()), true);
        assert!(q.shuffle);
        assert!(q.history().is_empty());
        assert!(same_tracks(&q.tracks(), &r));
        assert_ne!(q.tracks(), r, "the picks are shuffled");
        assert_eq!(tracks_of(q.context_order()), r);
        let added = q.enqueue_path(&more, true);
        assert_eq!(tracks_of(&added), more, "the new entries in the given order");
        assert!(added.iter().all(|a| q.upcoming().iter().any(|e| e.id == a.id)));
        let cur = q.current().unwrap();
        q.set_shuffle(false);
        let mut want = r.clone();
        want.extend_from_slice(&more);
        assert_eq!(q.tracks(), want);
        assert_eq!(q.current(), Some(cur));
        // Shuffle off: the setting alone shuffles nothing.
        q.set_path(&r, QueueOrigin::Custom("радио".into()), true);
        assert_eq!(q.tracks(), r);
        let added = q.enqueue_path(&more, true);
        assert_eq!(tracks_of(&added), more);
        assert_eq!(q.tracks()[r.len()..].to_vec(), more);
    }

    #[test]
    fn edit_upcoming() {
        let t = ids(4);
        let mut q = Queue::default();
        q.set(&t, 0, QueueOrigin::None);
        let up: Vec<u64> = q.upcoming().iter().map(|e| e.id).collect();
        assert!(q.remove(up[0]));
        assert_eq!(q.upcoming().len(), 2);
        assert!(q.move_next_to(up[2], up[1], false));
        assert_eq!(q.upcoming()[0].track, t[3]);
        let extra = ids(1);
        q.play_next(&extra);
        assert_eq!(q.upcoming()[0].track, extra[0]);
        q.clear_upcoming();
        assert!(q.upcoming().is_empty());
        assert_eq!(q.current().map(|e| e.track), Some(t[0]));
    }

    #[test]
    fn replace_keeping_current_preserves_entry_and_bumps_generation() {
        let t = ids(4);
        let mut q = Queue::default();
        assert!(!q.replace_keeping_current(QueueOrigin::None));
        q.new_list(ListShuffle::Button, Some(ListKind::Album));
        q.set(&t, 2, QueueOrigin::Album("Album".into()));
        let cur = q.current().unwrap();
        let gen_before = q.generation();
        assert_eq!(q.list_kind(), Some(ListKind::Album));

        let radio_origin = nikgob_view::RadioTitle::Seed("Seed".into()).to_queue_origin();
        q.new_list(ListShuffle::Button, None);
        assert!(q.replace_keeping_current(radio_origin.clone()));
        assert_eq!(q.current(), Some(cur));
        assert!(q.history().is_empty());
        assert!(q.upcoming().is_empty());
        assert_eq!(q.origin, radio_origin);
        assert_eq!(q.list_kind(), None);
        assert_eq!(q.generation(), gen_before + 1);
    }

    /// «Отменить» after «Очистить»: what was before and after the current
    /// track comes back in its order, the current one stays current.
    #[test]
    fn a_cleared_queue_comes_back() {
        let t = ids(5);
        let mut q = Queue::default();
        q.set(&t, 2, QueueOrigin::None);
        let cur = q.current().map(|e| e.id);
        let before: Vec<TrackId> = q.history().iter().map(|e| e.track).collect();
        let after: Vec<TrackId> = q.upcoming().iter().map(|e| e.track).collect();
        q.clear_upcoming();
        q.restore_around(&before, &after);
        assert_eq!(q.current().map(|e| e.id), cur);
        assert_eq!(q.tracks(), t);
        assert_eq!(q.upcoming().iter().map(|e| e.track).collect::<Vec<_>>(), &t[3..]);
        // Shuffle off later keeps them in their places too.
        q.set_shuffle(true);
        q.set_shuffle(false);
        assert_eq!(q.tracks(), t);
    }

    /// A damaged snapshot whose `original` repeats indices (same length as
    /// `items`, not a valid permutation) must fall back to play order so
    /// disabling shuffle cannot duplicate entry ids or trap `advance_auto`.
    #[test]
    fn restore_rejects_duplicate_original_indices() {
        let t = ids(4);
        let snap = Snapshot {
            items: t.clone(),
            original: vec![0, 1, 0, 3],
            pos: Some(0),
            shuffle: true,
            repeat: 0,
            context: None,
            origin: Some(QueueOrigin::None),
            kind: None,
        };
        let mut q = Queue::default();
        q.restore(&snap);
        q.set_shuffle(false);
        assert_eq!(q.tracks(), t);
        let mut seen = Vec::new();
        while let Some(e) = q.current() {
            seen.push(e.track);
            if q.advance_auto().is_none() {
                break;
            }
            assert!(seen.len() <= t.len(), "advance_auto looped on restored queue");
        }
        assert_eq!(seen, t);
    }
}
