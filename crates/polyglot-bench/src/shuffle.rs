//! Seeded, deterministic Fisher–Yates shuffle for exercise ordering.
//!
//! A small LCG (Numerical Recipes constants) keeps the crate free of a
//! random-number dependency; the same seed always yields the same order.

/// Shuffle `items` in place using the given seed.
///
/// The shuffle is a pure function of `(items, seed)`: calling it twice with
/// the same seed on the same input produces the identical permutation.
pub fn seeded_shuffle<T>(items: &mut [T], seed: u64) {
    // Golden-ratio (Fibonacci hashing) constant: diffuses the raw seed
    // so nearby seeds do not produce correlated first LCG steps.
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    if items.len() < 2 {
        return;
    }
    for i in (1..items.len()).rev() {
        // Numerical Recipes LCG.
        state = state
            .wrapping_mul(636_413_622_382_140_593)
            .wrapping_add(1_442_695_040_888_963_407);
        // Take the high 32 bits (`>> 33` keeps bits 33..64 of the
        // 64-bit state): the LCG's low bits are correlated, the
        // high bits are not. Modulo bias is negligible for the
        // <=225 items shuffled here.
        let j = (state >> 33) as usize % (i + 1);
        items.swap(i, j);
    }
}
