//! The two functions the kernel tells bytes apart by.
//!
//! - [`Blake3`], its output cut to 128 bits ([`Hash128`]): the journal's chain, the `lift` of the content hash, and
//!   a link's checksum of its extents. It is the function of the BLAKE3 paper (O'Connor, Aumasson, Neves and
//!   Wilcox-O'Hearn, 2020) in its plain hashing mode, with no key and no context.
//! - [`crc32c`]: a record's own checksum and a page's. It is the CRC of RFC 3720, appendix B.4: the Castagnoli
//!   polynomial, reflected, with all ones going in and the result inverted.
//!
//! Both are written here from those documents, with no `unsafe` and nothing for a particular processor. Each is
//! held to its official test vectors by a check its author did not write (`docs/design.md`, Commit, durability
//! and recovery). The real system has the CRC by the processor's own instruction as well, held to this one on
//! every input it is tried with (`hardwood_sys::crc32c`).

/// The first sixteen bytes of a BLAKE3 hash.
pub type Hash128 = [u8; 16];

const OUT: usize = 32;
const BLOCK: usize = 64;
/// How many bytes a chunk is: what a hash resumed before its last is given again ([`Blake3::resumed`]).
pub const CHUNK: usize = 1024;

const CHUNK_START: u32 = 1 << 0;
const CHUNK_END: u32 = 1 << 1;
const PARENT: u32 = 1 << 2;
const ROOT: u32 = 1 << 3;

/// The initial value: SHA-256's.
const IV: [u32; 8] =
    [0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A, 0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19];

/// Where each word of the message goes for the next round.
const PERMUTATION: [usize; 16] = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8];

fn mix(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize, x: u32, y: u32) {
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(x);
    state[d] = (state[d] ^ state[a]).rotate_right(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(12);
    state[a] = state[a].wrapping_add(state[b]).wrapping_add(y);
    state[d] = (state[d] ^ state[a]).rotate_right(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_right(7);
}

fn round(state: &mut [u32; 16], words: &[u32; 16]) {
    // The columns, then the diagonals.
    mix(state, 0, 4, 8, 12, words[0], words[1]);
    mix(state, 1, 5, 9, 13, words[2], words[3]);
    mix(state, 2, 6, 10, 14, words[4], words[5]);
    mix(state, 3, 7, 11, 15, words[6], words[7]);
    mix(state, 0, 5, 10, 15, words[8], words[9]);
    mix(state, 1, 6, 11, 12, words[10], words[11]);
    mix(state, 2, 7, 8, 13, words[12], words[13]);
    mix(state, 3, 4, 9, 14, words[14], words[15]);
}

/// The compression function: seven rounds over a chaining value, a block, where the block is and how it is used.
///
/// It gives the eight words that are a chaining value and the first 32 bytes of output. BLAKE3 defines eight
/// more, which only its extended output reads; the kernel has no extended output, so they are not made.
fn compress(chaining: &[u32; 8], block: &[u32; 16], counter: u64, len: u32, flags: u32) -> [u32; 8] {
    let mut state = [0; 16];
    state[..8].copy_from_slice(chaining);
    state[8..12].copy_from_slice(&IV[..4]);
    (state[12], state[13], state[14], state[15]) = (counter as u32, (counter >> 32) as u32, len, flags);
    let mut words = *block;
    for rounds_left in (0..7).rev() {
        round(&mut state, &words);
        if rounds_left > 0 {
            let mut permuted = [0; 16];
            for (to, from) in PERMUTATION.iter().enumerate() {
                permuted[to] = words[*from];
            }
            words = permuted;
        }
    }
    core::array::from_fn(|word| state[word] ^ state[word + 8])
}

fn words(block: &[u8; BLOCK]) -> [u32; 16] {
    let mut words = [0; 16];
    for (word, bytes) in words.iter_mut().zip(block.as_chunks::<4>().0) {
        *word = u32::from_le_bytes(*bytes);
    }
    words
}

/// What a chunk or a pair of subtrees comes to, before it is known whether it is the root: the last compression
/// is made once that is known.
#[derive(Clone, Copy)]
struct Node {
    chaining: [u32; 8],
    block: [u32; 16],
    counter: u64,
    len: u32,
    flags: u32,
}

impl Node {
    fn chaining_value(&self) -> [u32; 8] {
        compress(&self.chaining, &self.block, self.counter, self.len, self.flags)
    }

    fn root(&self) -> [u8; OUT] {
        let state = compress(&self.chaining, &self.block, 0, self.len, self.flags | ROOT);
        let mut out = [0; OUT];
        for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(&state) {
            *bytes = word.to_le_bytes();
        }
        out
    }

    fn parent(left: &[u32; 8], right: &[u32; 8]) -> Node {
        let mut block = [0; 16];
        block[..8].copy_from_slice(left);
        block[8..].copy_from_slice(right);
        Node { chaining: IV, block, counter: 0, len: BLOCK as u32, flags: PARENT }
    }
}

/// A chunk being filled: up to 1024 bytes, sixteen blocks, each compressed into the chaining value of the last.
#[derive(Clone, Copy)]
struct Chunk {
    chaining: [u32; 8],
    counter: u64,
    block: [u8; BLOCK],
    held: usize,
    blocks_done: usize,
}

impl Chunk {
    fn new(counter: u64) -> Chunk {
        Chunk { chaining: IV, counter, block: [0; BLOCK], held: 0, blocks_done: 0 }
    }

    fn len(&self) -> usize {
        BLOCK * self.blocks_done + self.held
    }

    fn start(&self) -> u32 {
        if self.blocks_done == 0 { CHUNK_START } else { 0 }
    }

    fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full block is compressed only when more follows: the last block of a chunk is the node's.
            if self.held == BLOCK {
                self.chaining = compress(&self.chaining, &words(&self.block), self.counter, BLOCK as u32, self.start());
                self.blocks_done += 1;
                (self.block, self.held) = ([0; BLOCK], 0);
            }
            let take = (BLOCK - self.held).min(input.len());
            debug_assert!(take > 0, "what is full was closed, and there is more to take");
            self.block[self.held..self.held + take].copy_from_slice(&input[..take]);
            self.held += take;
            input = &input[take..];
        }
    }

    fn node(&self) -> Node {
        Node {
            chaining: self.chaining,
            block: words(&self.block),
            counter: self.counter,
            len: self.held as u32,
            flags: self.start() | CHUNK_END,
        }
    }
}

/// A BLAKE3 hash of bytes given in any number of pieces.
#[derive(Clone)]
pub struct Blake3 {
    chunk: Chunk,
    /// The chaining value of each whole subtree to the left of the chunk being filled, largest first: one for
    /// each bit set in the number of chunks done.
    subtrees: [[u32; 8]; 54],
    held: usize,
}

impl Default for Blake3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Blake3 {
    /// A hash of nothing yet.
    #[must_use]
    pub fn new() -> Blake3 {
        Blake3 { chunk: Chunk::new(0), subtrees: [[0; 8]; 54], held: 0 }
    }

    /// Take `input` after everything given before.
    pub fn update(&mut self, mut input: &[u8]) {
        while !input.is_empty() {
            // A full chunk is closed only when more follows: the last chunk may be the root.
            if self.chunk.len() == CHUNK {
                let mut chaining = self.chunk.node().chaining_value();
                let mut chunks = self.chunk.counter + 1;
                // Each pair of subtrees of one size is joined into one of the next.
                while chunks & 1 == 0 {
                    self.held -= 1;
                    chaining = Node::parent(&self.subtrees[self.held], &chaining).chaining_value();
                    chunks >>= 1;
                }
                self.subtrees[self.held] = chaining;
                self.held += 1;
                self.chunk = Chunk::new(self.chunk.counter + 1);
            }
            let take = (CHUNK - self.chunk.len()).min(input.len());
            debug_assert!(take > 0, "what is full was closed, and there is more to take");
            self.chunk.update(&input[..take]);
            input = &input[take..];
        }
    }

    /// The hash of everything given, all 32 bytes of it.
    #[must_use]
    pub fn finish(&self) -> [u8; OUT] {
        let mut node = self.chunk.node();
        for left in self.subtrees[..self.held].iter().rev() {
            node = Node::parent(left, &node.chaining_value());
        }
        node.root()
    }

    /// The hash of everything given, cut to its first sixteen bytes.
    #[must_use]
    pub fn finish_128(&self) -> Hash128 {
        let mut cut = [0; 16];
        cut.copy_from_slice(&self.finish()[..16]);
        cut
    }

    /// What it has made of every chunk before the last, which is all it needs to go on once it is given that chunk again:
    /// how many chunks there are before it, and the chaining value of each whole subtree of them, largest first, as
    /// bytes. The last chunk, of one byte to a whole one, is still open, since it may be the root. Of nothing, nothing.
    pub fn before_the_last_chunk(&self) -> (u64, impl Iterator<Item = [u8; 32]> + '_) {
        let bytes = |chaining: &[u32; 8]| {
            let mut out = [0; 32];
            for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(chaining) {
                *bytes = word.to_le_bytes();
            }
            out
        };
        (self.chunk.counter, self.subtrees[..self.held].iter().map(bytes))
    }

    /// A hash that has taken `chunks` whole chunks, which come to `stack` as [`Blake3::before_the_last_chunk`] said:
    /// the bytes from there are to be given it. None if the stack is not one of that many chunks: one value for each
    /// bit set in their number.
    #[must_use]
    pub fn resumed(chunks: u64, stack: &[[u8; 32]]) -> Option<Blake3> {
        if stack.len() != chunks.count_ones() as usize {
            return None;
        }
        let mut hash = Blake3 { chunk: Chunk::new(chunks), subtrees: [[0; 8]; 54], held: stack.len() };
        for (held, bytes) in hash.subtrees.iter_mut().zip(stack) {
            for (word, four) in held.iter_mut().zip(bytes.as_chunks::<4>().0) {
                *word = u32::from_le_bytes(*four);
            }
        }
        Some(hash)
    }

    #[cfg(test)]
    fn of_whole(input: &[u8]) -> [u8; OUT] {
        let mut hash = Blake3::new();
        hash.update(input);
        hash.finish()
    }

    /// The hash of `input`, cut to its first sixteen bytes.
    #[must_use]
    pub fn of(input: &[u8]) -> Hash128 {
        let mut hash = Blake3::new();
        hash.update(input);
        hash.finish_128()
    }
}

/// The Castagnoli polynomial, reflected.
const CASTAGNOLI: u32 = 0x82F6_3B78;

/// For each byte, what the division comes to once the byte and so many bytes after it have gone in: `TABLES[0]`
/// of the byte alone, which is eight steps, and `TABLES[n]` of the byte with `n` bytes of zeros after it.
///
/// A CRC is linear over XOR, so the eight bytes of a word are divided each on its own, as the byte it is with
/// zeros where the bytes after it in the word lie, and the eight answers XORed (Kounavis and Berry, *A
/// Systematic Approach to Building High Performance Software-based CRC Generators*, 2005: slicing by eight).
const TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ CASTAGNOLI } else { crc >> 1 };
            bit += 1;
        }
        tables[0][byte] = crc;
        byte += 1;
    }
    let mut zeros = 1;
    while zeros < 8 {
        let mut byte = 0;
        while byte < 256 {
            // One more byte of zeros: the eight steps of a byte, the byte being the low eight bits.
            let crc = tables[zeros - 1][byte];
            tables[zeros][byte] = (crc >> 8) ^ tables[0][(crc & 0xFF) as usize];
            byte += 1;
        }
        zeros += 1;
    }
    tables
};

/// The CRC32C of `input` after `before`, which is the CRC32C of everything before it, or 0 if nothing is.
///
/// It takes eight bytes at a step, and what is left after the last eight a byte at a step. A page is 4 KiB of
/// it on every read that first meets the page, which is why it is not the one table a byte at a time it was
/// (`docs/plan.md`, Decisions made in this repository).
#[must_use]
pub fn crc32c(before: u32, input: &[u8]) -> u32 {
    let mut crc = !before;
    let (eights, rest) = input.as_chunks::<8>();
    for &[a, b, c, d, e, f, g, h] in eights {
        // The sum so far goes into the first four bytes, as it goes into each byte a byte at a time.
        let [a, b, c, d] = (crc ^ u32::from_le_bytes([a, b, c, d])).to_le_bytes();
        crc = TABLES[7][usize::from(a)]
            ^ TABLES[6][usize::from(b)]
            ^ TABLES[5][usize::from(c)]
            ^ TABLES[4][usize::from(d)]
            ^ TABLES[3][usize::from(e)]
            ^ TABLES[2][usize::from(f)]
            ^ TABLES[1][usize::from(g)]
            ^ TABLES[0][usize::from(h)];
    }
    for byte in rest {
        crc = (crc >> 8) ^ TABLES[0][usize::from((crc as u8) ^ byte)];
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::{BLOCK, Blake3, CHUNK, crc32c};

    fn hex(bytes: &[u8]) -> [u8; 64] {
        let mut hex = [0; 64];
        for (pair, byte) in hex.as_chunks_mut::<2>().0.iter_mut().zip(bytes) {
            pair[0] = b"0123456789abcdef"[usize::from(byte >> 4)];
            pair[1] = b"0123456789abcdef"[usize::from(byte & 15)];
        }
        hex
    }

    /// The two hashes of this function that are quoted wherever it is described. The official vectors, at every
    /// length that matters, are a check its author did not write.
    #[test]
    fn the_hash_of_nothing_and_of_three_letters_are_the_published_ones() {
        let empty = Blake3::new().finish();
        assert_eq!(&hex(&empty), b"af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262");
        let mut abc = Blake3::new();
        abc.update(b"abc");
        assert_eq!(&hex(&abc.finish()), b"6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85");
        assert_eq!(Blake3::of(b"abc"), abc.finish()[..16]);
    }

    /// Stopped after any number of bytes and resumed from what it had made of every chunk before the last, given that
    /// chunk again and what follows, it comes to the hash of all of them: at every length around the ends of chunks and of
    /// subtrees of them.
    #[test]
    fn a_hash_resumed_before_its_last_chunk_is_the_hash_of_everything() {
        let mut input = [0u8; 9 * CHUNK + 3];
        for (at, byte) in input.iter_mut().enumerate() {
            *byte = (at % 251) as u8;
        }
        let ends = (0..=input.len()).filter(|len| len % CHUNK < 3 || CHUNK - len % CHUNK < 3 || len % 97 == 0);
        for stop in ends {
            let mut hash = Blake3::new();
            hash.update(&input[..stop]);
            let (chunks, stack) = hash.before_the_last_chunk();
            let stack: [[u8; 32]; 4] = {
                let mut held = [[0; 32]; 4];
                let mut count = 0;
                for (at, value) in stack.enumerate() {
                    held[at] = value;
                    count += 1;
                }
                assert_eq!(count, chunks.count_ones() as usize, "{stop}");
                held
            };
            let stack = &stack[..chunks.count_ones() as usize];
            // The last chunk is open, from one byte to all of it; there is none of nothing.
            let from = chunks as usize * CHUNK;
            assert!(stop == 0 || (from < stop && stop <= from + CHUNK), "{stop}");
            for more in [0, 1, CHUNK - 1, CHUNK, 3 * CHUNK + 1].into_iter().filter(|more| stop + more <= input.len()) {
                let mut resumed = Blake3::resumed(chunks, stack).expect("it is one");
                resumed.update(&input[from..stop + more]);
                assert_eq!(resumed.finish(), Blake3::of_whole(&input[..stop + more]), "{stop} and {more}");
            }
        }
        assert!(Blake3::resumed(3, &[[0; 32]]).is_none());
        assert!(Blake3::resumed(4, &[[0; 32]]).is_some());
    }

    /// However the bytes are cut into pieces, the hash is the one of them all at once: at every length around
    /// the end of a block and of one, two, three and four chunks.
    #[test]
    fn bytes_given_in_pieces_hash_as_the_same_bytes_given_at_once() {
        let mut input = [0u8; 4 * CHUNK + 2];
        for (at, byte) in input.iter_mut().enumerate() {
            *byte = (at % 251) as u8;
        }
        let ends = [0, 1, BLOCK - 1, BLOCK, BLOCK + 1, CHUNK - 1, CHUNK, CHUNK + 1, 2 * CHUNK, 2 * CHUNK + 1];
        let ends = ends.into_iter().chain([3 * CHUNK, 3 * CHUNK + 1, 4 * CHUNK, 4 * CHUNK + 1, 4 * CHUNK + 2]);
        let mut seen: [[u8; 32]; 15] = [[0; 32]; 15];
        for (nth, len) in ends.enumerate() {
            let mut whole = Blake3::new();
            whole.update(&input[..len]);
            for piece in [1, 3, BLOCK - 1, BLOCK, BLOCK + 1, CHUNK, CHUNK + 1] {
                let mut pieces = Blake3::new();
                input[..len].chunks(piece).for_each(|piece| pieces.update(piece));
                assert_eq!(pieces.finish(), whole.finish(), "{len} bytes, {piece} at a time");
            }
            // And no two of these lengths hash alike.
            assert!(!seen[..nth].contains(&whole.finish()), "{len}");
            seen[nth] = whole.finish();
        }
    }

    /// RFC 3720, appendix B.4, and the check value every catalogue of CRCs gives for this one.
    #[test]
    fn the_crc_of_the_rfc_s_four_inputs_and_of_the_nine_digits_are_the_published_ones() {
        assert_eq!(crc32c(0, b"123456789"), 0xE306_9283);
        assert_eq!(crc32c(0, &[0; 32]), 0x8A91_36AA);
        assert_eq!(crc32c(0, &[0xFF; 32]), 0x62A8_AB43);
        let mut up = [0u8; 32];
        for (at, byte) in up.iter_mut().enumerate() {
            *byte = at as u8;
        }
        assert_eq!(crc32c(0, &up), 0x46DD_794E);
        up.reverse();
        assert_eq!(crc32c(0, &up), 0x113F_DB5C);
        assert_eq!(crc32c(0, &[]), 0);
    }

    /// The CRC as RFC 3720 defines it, a bit at a step with no table: what the tables are a faster way to.
    fn a_bit_at_a_step(input: &[u8]) -> u32 {
        let mut crc = !0u32;
        for byte in input {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// Every length from none to past a hundred words, so every count of whole words with every count of bytes
    /// left over, from every place in a word a first byte can lie.
    #[test]
    fn a_crc_is_the_one_a_bit_at_a_step_gives_at_every_length_from_every_place_in_a_word() {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut bytes = [0u8; 840];
        for byte in &mut bytes {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            *byte = (state >> 56) as u8;
        }
        for from in 0..8 {
            for len in 0..=bytes.len() - from {
                let input = &bytes[from..from + len];
                assert_eq!(crc32c(0, input), a_bit_at_a_step(input), "of {len} bytes from {from}");
            }
        }
    }

    #[test]
    fn a_crc_carried_on_is_the_crc_of_it_all() {
        let input = b"a record is checked in two parts, its header and what follows";
        for cut in 0..=input.len() {
            assert_eq!(crc32c(crc32c(0, &input[..cut]), &input[cut..]), crc32c(0, input));
        }
    }
}
