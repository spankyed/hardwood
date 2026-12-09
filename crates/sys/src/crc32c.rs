//! CRC32C by the processor's own instruction, where the processor has one (`docs/design.md`, Commit, durability
//! and recovery; Kernels).
//!
//! The format's [`hash::crc32c`] is the function: written from RFC 3720, with tables, for any processor. This is
//! the same function on every input, and nothing else is promised of it. It is here and not there because using
//! an instruction a processor may lack is `unsafe`, and the format holds none.
//!
//! - **x86-64:** `crc32`, of SSE4.2, which divides by the Castagnoli polynomial and no other.
//! - **AArch64:** `crc32cx` and `crc32cb`, of the CRC extension, optional in ARMv8.0 and in every one since.
//!
//! Each takes the sum so far and eight bytes, or one, and gives the sum with them gone in, as a step of the
//! tables does: the sum is carried inverted, the bytes of a word go in lowest first, which is the order they lie
//! in, and so the words are read little-endian whatever the machine is.
//!
//! Whether the processor has it is asked of the processor as the program runs, since a program built for a kind
//! of processor runs on every one of the kind. The standard library asks once and remembers.

use hardwood_kernel::hash;

/// The CRC32C of `input` after `before`, which is the CRC32C of everything before it, or 0 if nothing is: what
/// [`hash::crc32c`] gives, on every input.
///
/// It is the processor's instruction where the processor has one, and [`hash::crc32c`] itself where it has not.
#[must_use]
pub fn crc32c(before: u32, input: &[u8]) -> u32 {
    match Instruction::here() {
        Some(instruction) => instruction.crc32c(before, input),
        None => hash::crc32c(before, input),
    }
}

/// That the processor this runs on has the instruction. One is made only by [`Instruction::here`], and only
/// where the processor said so: to hold one is to have asked.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct Instruction(());

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
impl Instruction {
    /// One, if this processor has the instruction.
    fn here() -> Option<Instruction> {
        #[cfg(target_arch = "aarch64")]
        let has = std::arch::is_aarch64_feature_detected!("crc");
        #[cfg(target_arch = "x86_64")]
        let has = std::arch::is_x86_feature_detected!("sse4.2");
        has.then_some(Instruction(()))
    }

    fn crc32c(self, before: u32, input: &[u8]) -> u32 {
        #[cfg(test)]
        tests::TAKEN.with(|taken| taken.set(taken.get() + 1));
        // SAFETY: `by_instruction` is sound to call on a processor that has the feature it is built with, and
        // on no other. `self` is an `Instruction`, which only `Instruction::here` makes, and it makes one only
        // where the processor this runs on said it has that feature. A process does not move to another
        // processor of fewer features while it runs.
        unsafe { by_instruction(before, input) }
    }
}

/// A kind of processor that has no such instruction here: there is none to hold.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
#[derive(Clone, Copy)]
enum Instruction {}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
impl Instruction {
    fn here() -> Option<Instruction> {
        None
    }

    fn crc32c(self, _before: u32, _input: &[u8]) -> u32 {
        match self {}
    }
}

/// Eight bytes at a step, and what is left after the last eight a byte at a step.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
fn by_instruction(before: u32, input: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};

    let mut crc = !before;
    let (eights, rest) = input.as_chunks::<8>();
    for eight in eights {
        crc = __crc32cd(crc, u64::from_le_bytes(*eight));
    }
    for byte in rest {
        crc = __crc32cb(crc, *byte);
    }
    !crc
}

/// Eight bytes at a step, and what is left after the last eight a byte at a step.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
fn by_instruction(before: u32, input: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};

    let mut crc = !before;
    let (eights, rest) = input.as_chunks::<8>();
    for eight in eights {
        // The instruction's sum is 32 bits in a 64-bit register, the upper half zero going in and coming out.
        crc = _mm_crc32_u64(u64::from(crc), u64::from_le_bytes(*eight)) as u32;
    }
    for byte in rest {
        crc = _mm_crc32_u8(crc, *byte);
    }
    !crc
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use hardwood_kernel::hash;

    use super::{Instruction, crc32c};

    thread_local! {
        /// How many sums the instruction has taken on this thread, which is this test's: nothing a sum says
        /// tells which took it.
        pub(super) static TAKEN: Cell<u64> = const { Cell::new(0) };
    }

    /// Bytes that are the same on every run.
    fn bytes(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (state >> 56) as u8
            })
            .collect()
    }

    /// RFC 3720, appendix B.4, and the check value every catalogue of CRCs gives for this one: held to what is
    /// published, and not only to the format's.
    #[test]
    fn the_crc_of_the_rfc_s_four_inputs_and_of_the_nine_digits_are_the_published_ones() {
        assert_eq!(crc32c(0, b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(0, &[0; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(0, &[0xFF; 32]), 0x62A8_AB43);
        let mut up: Vec<u8> = (0..32).collect();
        assert_eq!(crc32c(0, &up), 0x46DD_794E);
        up.reverse();
        assert_eq!(crc32c(0, &up), 0x113F_DB5C);
        assert_eq!(crc32c(0, &[]), 0);
    }

    /// Every count of whole words with every count of bytes left over, to past three pages, begun from nothing
    /// and from a sum.
    #[test]
    fn it_is_the_format_s_at_every_length_to_three_pages() {
        let bytes = bytes(0xC2C, 3 * 4096 + 9);
        for len in 0..=bytes.len() {
            let input = &bytes[..len];
            assert_eq!(crc32c(0, input), hash::crc32c(0, input), "of {len} bytes");
            let before = len as u32 ^ 0x5EA1_ED00;
            assert_eq!(crc32c(before, input), hash::crc32c(before, input), "of {len} bytes after {before:#x}");
        }
    }

    /// From every place a first byte can lie in a word, and in the word after: the bytes go in as they lie, and
    /// not as the memory they lie in is aligned.
    #[test]
    fn it_is_the_format_s_from_every_place_in_a_word() {
        let bytes = bytes(0xA119, 4096 + 16 + 300);
        for from in 0..16 {
            for len in (0..300).chain([4096]) {
                let input = &bytes[from..from + len];
                assert_eq!(crc32c(0, input), hash::crc32c(0, input), "of {len} bytes from {from}");
            }
        }
    }

    /// A sum is carried on, as a page's is around the four bytes that carry it, and it may be carried from the
    /// format's into this one and back: they are one function.
    #[test]
    fn a_sum_carried_on_from_any_split_and_from_the_format_s_is_the_sum_of_the_whole() {
        let bytes = bytes(0x5EA1, 700);
        let whole = hash::crc32c(0, &bytes);
        for split in 0..=bytes.len() {
            let (first, rest) = bytes.split_at(split);
            assert_eq!(crc32c(crc32c(0, first), rest), whole, "split at {split}");
            assert_eq!(crc32c(hash::crc32c(0, first), rest), whole, "the format's carried on here, at {split}");
            assert_eq!(hash::crc32c(crc32c(0, first), rest), whole, "this one carried on there, at {split}");
        }
    }

    /// A processor that has the instruction is asked, and what it has takes every sum. Nothing a sum says tells
    /// which took it, so the instruction's are counted.
    #[test]
    fn the_instruction_takes_every_sum_wherever_the_processor_has_one() {
        #[cfg(target_arch = "aarch64")]
        let has = std::arch::is_aarch64_feature_detected!("crc");
        #[cfg(target_arch = "x86_64")]
        let has = std::arch::is_x86_feature_detected!("sse4.2");
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        let has = false;
        assert_eq!(Instruction::here().is_some(), has);
        // Every Apple processor of this kind has it, so there the question has one answer.
        #[cfg(all(target_arch = "aarch64", target_os = "macos"))]
        assert!(has);

        let before = TAKEN.with(Cell::get);
        for input in [&b""[..], b"a", b"eight by", b"a word and more"] {
            assert_eq!(crc32c(7, input), hash::crc32c(7, input));
        }
        assert_eq!(TAKEN.with(Cell::get) - before, if has { 4 } else { 0 });
    }
    /// A file of the real system takes its sums by the instruction too: it is what the page store holds every page
    /// it reads to. The sum is the format's either way, so the instruction's are counted.
    #[test]
    fn a_file_s_sum_is_the_instruction_s_wherever_the_processor_has_one() {
        use hardwood_kernel::system::File as _;

        let path = std::env::temp_dir().join(format!("hardwood-sum-by-instruction-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("made");
        let handle = crate::Handle::of(file, false, true);
        let page = bytes(0xF11E, 4096);

        let before = TAKEN.with(Cell::get);
        assert_eq!(handle.crc32c(0, &page), hash::crc32c(0, &page));
        assert_eq!(handle.crc32c(7, &page[..9]), hash::crc32c(7, &page[..9]));
        assert_eq!(TAKEN.with(Cell::get) - before, if Instruction::here().is_some() { 2 } else { 0 });

        drop(handle);
        let _ = std::fs::remove_file(path);
    }
}
