//! The benchmark's own global allocator: mimalloc (as the player uses),
//! counting allocations and the bytes asked for, so every scenario says
//! how much it allocates per frame or per operation.

// A global allocator is unsafe by its nature.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Keeps each counter on a cache line of its own.
#[repr(align(64))]
struct Padded(AtomicU64);

static ALLOCS: Padded = Padded(AtomicU64::new(0));
static BYTES: Padded = Padded(AtomicU64::new(0));

struct Counting;

#[inline]
fn note(size: usize) {
    ALLOCS.0.fetch_add(1, Relaxed);
    BYTES.0.fetch_add(size as u64, Relaxed);
}

// SAFETY: every call goes to mimalloc with the caller's own arguments; the
// counting only reads the layout.
unsafe impl GlobalAlloc for Counting {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let p = unsafe { INNER.alloc(layout) };
        if !p.is_null() {
            note(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let p = unsafe { INNER.alloc_zeroed(layout) };
        if !p.is_null() {
            note(layout.size());
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as the caller promised for this call.
        unsafe { INNER.dealloc(ptr, layout) };
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let p = unsafe { INNER.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            note(new_size.saturating_sub(layout.size()));
        }
        p
    }
}

/// Allocations made and bytes asked for since the start.
#[derive(Clone, Copy, Debug, Default)]
pub struct Snapshot {
    pub allocs: u64,
    pub bytes: u64,
}

impl Snapshot {
    pub fn now() -> Self {
        Self { allocs: ALLOCS.0.load(Relaxed), bytes: BYTES.0.load(Relaxed) }
    }

    /// What was allocated between `self` and `later`.
    pub fn until(self, later: Self) -> Self {
        Self { allocs: later.allocs.saturating_sub(self.allocs), bytes: later.bytes.saturating_sub(self.bytes) }
    }
}
