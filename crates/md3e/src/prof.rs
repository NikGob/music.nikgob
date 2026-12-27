//! Where a slow frame spent its time: named scopes timed only while
//! something reads them (the frame-time log `NIKGOB_FRAMES`, the live perf
//! HUD, the benchmark), otherwise one relaxed load each.
//!
//! Readers hold a [`ProfGuard`] ([`guard`]); scopes are timed while any is
//! alive. [`enable`] is a guard kept for the rest of the run.

use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

/// How many readers want scopes timed.
static READERS: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static SPENT: RefCell<Vec<(&'static str, f32)>> = const { RefCell::new(Vec::new()) };
}

/// Starts timing scopes for the rest of the run.
pub fn enable() {
    READERS.fetch_add(1, Ordering::Relaxed);
}

/// Scopes are timed while this lives.
#[must_use = "scopes are timed only while the guard lives"]
pub struct ProfGuard(());

/// Starts timing scopes until the guard is dropped (the last one dropped
/// stops it and forgets what was timed).
pub fn guard() -> ProfGuard {
    READERS.fetch_add(1, Ordering::Relaxed);
    ProfGuard(())
}

impl Drop for ProfGuard {
    fn drop(&mut self) {
        let was = READERS.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
        if was <= 1 {
            clear();
        }
    }
}

/// Scopes are being timed.
pub fn is_enabled() -> bool {
    READERS.load(Ordering::Relaxed) > 0
}

/// Times until dropped, under `name` (scopes inside it count in both).
pub struct Scope(Option<(&'static str, Instant)>);

pub fn scope(name: &'static str) -> Scope {
    Scope(is_enabled().then(|| (name, Instant::now())))
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((name, at)) = self.0.take() {
            let ms = at.elapsed().as_secs_f32() * 1000.0;
            SPENT.with_borrow_mut(|v| match v.iter_mut().find(|(n, _)| *n == name) {
                Some(e) => e.1 += ms,
                None => v.push((name, ms)),
            });
        }
    }
}

/// The time of every scope since the last call, in milliseconds.
pub fn take() -> Vec<(&'static str, f32)> {
    SPENT.with_borrow_mut(std::mem::take)
}

/// The longest scopes since the last [`take`] or [`clear`], longest first,
/// into `out` without taking them (another reader may still take them);
/// returns how many were written. Allocates nothing.
pub fn peek_top(out: &mut [(&'static str, f32)]) -> usize {
    SPENT.with_borrow(|v| {
        let mut len = 0;
        for &(name, ms) in v {
            // Insertion into the short sorted list.
            let at = out[..len].iter().position(|(_, m)| ms > *m).unwrap_or(len);
            if at >= out.len() {
                continue;
            }
            let end = (len + 1).min(out.len());
            out.copy_within(at..end - 1, at + 1);
            out[at] = (name, ms);
            len = end;
        }
        len
    })
}

/// Forgets what was timed on this thread (keeps its buffer).
pub fn clear() {
    SPENT.with_borrow_mut(Vec::clear);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guards_count_and_peek_keeps_the_longest_first() {
        let before = is_enabled();
        {
            let _g = guard();
            assert!(is_enabled());
            clear();
            SPENT.with_borrow_mut(|v| v.extend([("a", 1.0), ("b", 3.0), ("c", 2.0), ("d", 0.5)]));
            let mut top = [("", 0.0); 2];
            assert_eq!(peek_top(&mut top), 2);
            assert_eq!(top, [("b", 3.0), ("c", 2.0)]);
            assert_eq!(take().len(), 4, "peek takes nothing");
        }
        assert_eq!(is_enabled(), before);
    }
}
