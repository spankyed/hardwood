//! `file.any-bytes-safe`, run on every push: what the fuzz target in `fuzz/` runs, on bytes made from seeds.
//!
//! The fuzzer is what holds the claim, and finds what a seed does not. This is the same code on a few hundred
//! thousand inputs, so that a reader that panics on a changed page is found by `cargo test`, on every system.

use hardwood_checks::Drawn;
use hardwood_checks::bytes::any_bytes;

/// An input from a seed: what is made of it, and bytes for that.
fn drawn(seed: u64) -> Vec<u8> {
    let mut drawn = Drawn::new(seed);
    let how = drawn.number() as u8;
    // A page as it is has a page's length or any other; a page that is changed is changed in a few places or in
    // many.
    let len = match how & 3 {
        0 => [0, 15, 16, 36, 66, 4096, 4097, 8192][drawn.below(8) as usize] + drawn.below(3) as usize,
        _ => 3 * [1, 2, 4, 16, 200][drawn.below(5) as usize] + drawn.below(4) as usize,
    };
    let mut bytes = vec![how];
    // A byte in every few is one of those that mean something where bytes are lengths and places.
    bytes.extend((0..len).map(|_| match drawn.below(6) {
        0 => [0, 1, 2, 0xFF, 0x10, 0x0F][drawn.below(6) as usize],
        _ => drawn.number() as u8,
    }));
    bytes
}

#[test]
fn bytes_from_two_hundred_thousand_seeds_are_read_without_a_panic() {
    for seed in 0..200_000 {
        any_bytes(&drawn(seed));
    }
}

/// Every place of a well made leaf and of a well made branch, changed to each of a few bytes, with the page's
/// checksum made right again: so that every byte of each layout is read as something it should not be.
#[test]
fn every_byte_of_a_leaf_and_of_a_branch_is_changed_and_read() {
    for how in [1_u8 | 4, 2 | 4, 1, 2] {
        for at in 0..4096_u16 {
            for put in [0x00, 0x01, 0x7F, 0x80, 0xFF] {
                let [low, high] = at.to_le_bytes();
                any_bytes(&[how, low, high, put]);
            }
        }
    }
}

#[test]
fn nothing_and_one_byte_are_read() {
    any_bytes(&[]);
    for how in 0..=255 {
        any_bytes(&[how]);
    }
}
