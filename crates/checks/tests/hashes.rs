//! The kernel's two hashes held to their published vectors, by a check their author did not write.
//!
//! **BLAKE3.** The official vectors are a file of BLAKE3's repository, kept here as it is there
//! (`vectors/blake3/`, which says where it is from and at which commit): 35 lengths from nothing to 102,400
//! bytes, each with the hash of that many bytes of a repeating run of 0 to 250. The kernel's BLAKE3 is the plain
//! hash and has neither of the function's other two modes, a keyed hash and a derived key, so the file's
//! vectors for those are read past: there is nothing here they could be held to. A vector is an extended
//! output; the kernel takes the first 32 bytes of it, and the first 16 where it keeps 128 bits. Every length is
//! hashed whole, in pieces of every size that crosses the function's blocks and chunks, and a byte at a time.
//!
//! **CRC32C.** Its vectors are the five of RFC 3720, appendix B.4, written out below, and the check value every
//! catalogue of checksums gives for it. They are of two lengths. So that every length is held, the kernel's
//! CRC32C, which goes a table at a time, is also held to one written here a bit at a time from the polynomial,
//! which is itself held to the same vectors: at every length to a few pages, at every split of an input in two,
//! and at every alignment its first byte can have.

use hardwood_checks::Drawn;
use hardwood_format::hash::{Blake3, crc32c};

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

/// The official vectors, as the file has them.
const VECTORS: &str = include_str!("vectors/blake3/test_vectors.json");

/// The lengths the official vectors have.
const LENGTHS: [usize; 35] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 63, 64, 65, 127, 128, 129, 1023, 1024, 1025, 2048, 2049, 3072, 3073, 4096, 4097, 5120,
    5121, 6144, 6145, 7168, 7169, 8192, 8193, 16384, 31744, 102_400,
];

/// What follows `"name": ` in `from`, to the comma or the end of the line, with any quotes taken off.
fn said<'a>(from: &'a str, name: &str) -> &'a str {
    let after = from.split_once(&format!("\"{name}\": ")).unwrap_or_else(|| panic!("a case has no {name}")).1;
    after.split([',', '\n']).next().expect("something follows").trim_matches('"')
}

/// Each case of the file: how many bytes are hashed, and the first 32 bytes of their hash.
fn cases() -> Vec<(usize, [u8; 32])> {
    let cases = VECTORS.split_once("\"cases\": [").expect("the file has cases").1;
    let read = |case: &str| {
        let len: usize = said(case, "input_len").parse().expect("a length");
        let hex = said(case, "hash");
        assert!(hex.len() >= 64 && hex.is_ascii(), "a hash of {} digits", hex.len());
        let byte = |nth: usize| u8::from_str_radix(&hex[2 * nth..2 * nth + 2], 16).expect("two digits of sixteen");
        (len, std::array::from_fn(byte))
    };
    cases.split('{').skip(1).map(read).collect()
}

/// What the vectors hash: so many bytes of a run of 0 to 250, again and again.
fn input(len: usize) -> Vec<u8> {
    (0..len).map(|nth| (nth % 251) as u8).collect()
}

// holds: hash.official-vectors
#[test]
fn the_file_of_vectors_is_the_one_that_was_taken() {
    assert_eq!(VECTORS.len(), 31_922);
    let cases = cases();
    assert_eq!(cases.iter().map(|(len, _)| *len).collect::<Vec<_>>(), LENGTHS);
    // The hash of nothing is quoted wherever the function is described.
    assert_eq!(cases[0].1[..4], [0xAF, 0x13, 0x49, 0xB9]);
}

// holds: hash.official-vectors
#[test]
fn blake3_gives_what_its_official_vectors_give_at_every_length_they_have() {
    for (len, hash) in cases() {
        let input = input(len);
        let mut whole = Blake3::new();
        whole.update(&input);
        assert_eq!(whole.finish(), hash, "of {len} bytes");
        assert_eq!(whole.finish_128()[..], hash[..16], "the first 128 bits, of {len} bytes");
        assert_eq!(Blake3::of(&input)[..], hash[..16], "in one call, of {len} bytes");
    }
}

/// The same hash however the bytes arrive: in pieces of each size about a block of 64 and a chunk of 1,024, a
/// byte at a time, and in pieces of sizes drawn from a seed.
// holds: hash.official-vectors
#[test]
fn blake3_gives_the_same_in_pieces_of_any_size() {
    let mut drawn = Drawn::new(0xB1A3);
    for (len, hash) in cases() {
        let input = input(len);
        for piece in [1, 2, 3, 63, 64, 65, 1023, 1024, 1025, 2048, 4097] {
            // Pieces of one and of two bytes are run at every length to 8,193 and not at the three longer:
            // a piece that small ends at every place in a block and in a chunk within the first few chunks, and
            // what is past them is more chunks of the same.
            if piece < 3 && len > 8193 {
                continue;
            }
            let mut hasher = Blake3::new();
            input.chunks(piece).for_each(|piece| hasher.update(piece));
            assert_eq!(hasher.finish(), hash, "of {len} bytes in pieces of {piece}");
        }
        let (mut hasher, mut rest) = (Blake3::new(), &input[..]);
        while !rest.is_empty() {
            let take = (1 + drawn.below(3000) as usize).min(rest.len());
            hasher.update(&rest[..take]);
            hasher.update(&[]);
            rest = &rest[take..];
        }
        assert_eq!(hasher.finish(), hash, "of {len} bytes in pieces of any size");
        // Read part-way and gone on with: finishing does not end a hash.
        let mut hasher = Blake3::new();
        hasher.update(&input[..len / 2]);
        let _ = hasher.finish();
        hasher.update(&input[len / 2..]);
        assert_eq!(hasher.finish(), hash, "of {len} bytes, read at half and gone on with");
    }
}
