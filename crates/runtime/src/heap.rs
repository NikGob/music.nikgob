//! The allocator's memory a worker kept after a burst.
//!
//! mimalloc keeps each thread's heap to itself: the pages a burst emptied
//! stay with the thread that did it until that thread collects, and no
//! other thread can collect them for it. So the workers that do bursts
//! (the analysis after a batch, the home and recommendation builds, the
//! radio's picks) call [`release_thread_memory`] when they are done and
//! nothing more waits; never the player loop, never per frame.

/// mimalloc 3's option indices and defaults checked before applying headless
/// allocator tuning (mirrors `crates/app/src/memory.rs::tune`).
#[cfg(feature = "mimalloc")]
mod option {
    use std::ffi::c_long;

    pub const PURGE_DELAY: (i32, c_long) = (15, 1000);
    pub const GENERIC_COLLECT: (i32, c_long) = (34, 10_000);
    pub const PAGE_FULL_RETAIN: (i32, c_long) = (36, 2);
    pub const PAGE_COMMIT_ON_DEMAND: (i32, c_long) = (40, 0);
    pub const MAJOR: i32 = 3;
}

/// Configures mimalloc 3.x for compact, prompt RSS return on headless hosts
/// (`nikgobd`). Safe to call before spawning worker threads; leaves options
/// untouched if the linked mimalloc major version or defaults differ.
#[cfg(feature = "mimalloc")]
#[allow(unsafe_code)]
pub fn tune_allocator() -> bool {
    use libmimalloc_sys as mi;
    const TUNING: [((i32, std::ffi::c_long), std::ffi::c_long); 4] = [
        (option::PAGE_COMMIT_ON_DEMAND, 2),
        (option::PURGE_DELAY, 500),
        (option::PAGE_FULL_RETAIN, 2),
        (option::GENERIC_COLLECT, 5_000),
    ];
    // SAFETY: plain calls into the linked mimalloc with option places verified
    // against major version 3 and their expected defaults before mutating.
    unsafe {
        if mi::mi_version() / 10_000 != option::MAJOR {
            return false;
        }
        if !TUNING.iter().all(|((at, default), _)| mi::mi_option_get(*at) == *default) {
            return false;
        }
        for ((at, _), value) in TUNING {
            mi::mi_option_set(at, value);
        }
        true
    }
}

/// No-op when built with the system allocator.
#[cfg(not(feature = "mimalloc"))]
pub fn tune_allocator() -> bool {
    false
}

/// Gives back what this thread's heap holds free (and decommits the freed
/// memory of every arena). A few ms at most; harmless where mimalloc is not
/// the allocator (a test's), as its own heap is then empty.
#[cfg(feature = "mimalloc")]
#[allow(unsafe_code)]
pub fn release_thread_memory() {
    // SAFETY: a plain call into mimalloc; it touches only this thread's
    // heap and the arenas' own locks.
    unsafe { libmimalloc_sys::mi_collect(true) };
}

/// The system allocator (the phone's build) gives back on its own.
#[cfg(not(feature = "mimalloc"))]
pub fn release_thread_memory() {}

#[cfg(test)]
mod tests {
    #[test]
    fn a_release_after_a_burst_is_fine() {
        let burst: Vec<Vec<u8>> = (0..2000).map(|i| vec![7u8; 16 + i * 13]).collect();
        let sum: usize = burst.iter().map(Vec::len).sum();
        drop(burst);
        super::release_thread_memory();
        super::release_thread_memory();
        let again: Vec<u8> = vec![1; sum];
        assert_eq!(again.len(), sum);
    }
}
