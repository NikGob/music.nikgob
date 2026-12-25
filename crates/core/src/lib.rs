//! Player core.

pub mod api_token;
pub mod clip_title;
pub mod cover_frame;
pub mod credit;
pub mod i18n;
pub mod indexer;
pub mod log_scrub;
pub mod lyrics;
pub mod mesh_ticket;
pub mod model;
pub mod names;
pub mod quality;
pub mod releases;
pub mod settings;
pub mod source;
pub mod streaming;
pub mod syllables;
pub mod translit;

pub use names::normal_isrc;

/// Shuffles `items` in place with an unbiased Fisher-Yates shuffle driven by SplitMix64.
pub fn fisher_yates_shuffle<T>(items: &mut [T], seed: u64) {
    let mut state = seed;
    for i in (1..items.len()).rev() {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let j = (z as usize) % (i + 1);
        items.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fisher_yates_shuffle_preserves_elements_and_varies_with_seed() {
        let mut empty: [u32; 0] = [];
        fisher_yates_shuffle(&mut empty, 0);
        assert!(empty.is_empty());

        let mut single = [42u32];
        fisher_yates_shuffle(&mut single, 0);
        assert_eq!(single, [42]);

        let base: Vec<u32> = (0..32).collect();
        let mut a = base.clone();
        let mut b = base.clone();
        let mut c = base.clone();
        fisher_yates_shuffle(&mut a, 0);
        fisher_yates_shuffle(&mut b, 0);
        fisher_yates_shuffle(&mut c, 1);
        assert_eq!(a, b, "same seed must be deterministic");
        assert_ne!(a, base, "zero seed must still shuffle");
        assert_ne!(a, c, "adjacent seeds must produce different permutations");
        a.sort_unstable();
        c.sort_unstable();
        assert_eq!(a, base);
        assert_eq!(c, base);
    }
}
