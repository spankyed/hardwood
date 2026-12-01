//! The kernel's checksum held to its published vectors, by a check its author did not write.
//!
//! This is the CRC32C half of `hash.official-vectors`. It carries no mark for the claim: the claim is of both
//! hashes, and BLAKE3's official vectors are a file of its repository (`test_vectors/test_vectors.json`: 35
//! lengths, each with a hash, a keyed hash and a derived key) that is not here yet. When it is, its check joins
//! this file and the mark with it.
//!
//! CRC32C's vectors are the five of RFC 3720, appendix B.4, written out below, and the check value every
//! catalogue of checksums gives for it. They are of two lengths. So that every length is held, the kernel's
//! CRC32C, which goes a table at a time, is also held to one written here a bit at a time from the polynomial,
//! which is itself held to the same vectors: at every length to a few pages, at every split of an input in two,
//! and at every alignment its first byte can have.

use hardwood_checks::Drawn;
use hardwood_format::hash::crc32c;

/// CRC32C, a bit at a time: the Castagnoli polynomial reflected, all ones going in, the result inverted.
fn bit_by_bit(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    !crc
}

/// RFC 3720, appendix B.4: what is summed, and the sum. The RFC prints a sum as the four bytes that go on the
/// wire, least significant first: `aa 36 91 8a` is 0x8A9136AA.
fn published() -> Vec<(Vec<u8>, u32)> {
    // An iSCSI Read (10) command, as the RFC gives it.
    let command: [u8; 48] = [
        0x01, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, //
        0x14, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x14, 0x00, 0x00, 0x00, 0x18, //
        0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];
    vec![
        (vec![0x00; 32], 0x8A91_36AA),
        (vec![0xFF; 32], 0x62A8_AB43),
        ((0x00..0x20).collect(), 0x46DD_794E),
        ((0x00..0x20).rev().collect(), 0x113F_DB5C),
        (command.to_vec(), 0xD996_3A56),
        // The check value: the sum of the nine digits.
        (b"123456789".to_vec(), 0xE306_9283),
    ]
}

#[test]
fn crc32c_gives_what_rfc_3720_gives() {
    for (input, sum) in published() {
        assert_eq!(crc32c(0, &input), sum, "the kernel's, of {input:02x?}");
        assert_eq!(bit_by_bit(&input), sum, "the one written here, of {input:02x?}");
    }
    assert_eq!(crc32c(0, &[]), 0);
}

#[test]
fn crc32c_is_the_same_a_bit_at_a_time_at_every_length_to_three_pages() {
    let mut drawn = Drawn::new(0xC2C);
    let bytes: Vec<u8> = (0..3 * 4096 + 9).map(|_| drawn.number() as u8).collect();
    for len in 0..=bytes.len() {
        assert_eq!(crc32c(0, &bytes[..len]), bit_by_bit(&bytes[..len]), "of {len} bytes");
    }
    // From every place a first byte can lie in a word, and a second word.
    for from in 0..16 {
        for len in [0, 1, 7, 8, 9, 63, 64, 65, 4096] {
            let input = &bytes[from..from + len];
            assert_eq!(crc32c(0, input), bit_by_bit(input), "of {len} bytes from {from}");
        }
    }
}

/// A sum is carried on: the sum of two stretches, the second begun from the sum of the first, is the sum of
/// both. That is how a page's is taken around the four bytes that carry it.
#[test]
fn crc32c_carried_on_from_any_split_is_the_sum_of_the_whole() {
    let mut drawn = Drawn::new(0x5EA1);
    let bytes: Vec<u8> = (0..700).map(|_| drawn.number() as u8).collect();
    let whole = bit_by_bit(&bytes);
    for split in 0..=bytes.len() {
        assert_eq!(crc32c(crc32c(0, &bytes[..split]), &bytes[split..]), whole, "split at {split}");
    }
    for (input, sum) in published() {
        let (first, rest) = input.split_at(input.len() / 3);
        assert_eq!(crc32c(crc32c(0, first), rest), sum);
    }
}
