//! A value's head: where the bytes of a value that has been appended to lie, and what its hash had made of them
//! before their last chunk.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..16 | the page's header, its kind a head and its entries the number of runs |
//! | 16..24 | how many bytes the value is |
//! | 24..40 | what they hash to, as the value's cell says |
//! | then | each run, in the order of the bytes: its first page (six bytes) and how many pages it is (six bytes) |
//! | then | what the hash made of every chunk before the last: a chaining value of 32 bytes for each bit set in their number, largest first ([`Blake3::before_the_last_chunk`]) |
//! | to the end | zero |
//!
//! The value is its runs' pages one after another, cut to its length: every page is full but the last, which is
//! filled out with zeros.
//!
//! **An append writes the end.** A value put whole lies in one run, and its cell says where that begins. Appended
//! to, it is given a head. The new bytes go into a run of their own, after a copy of the value's last page if that
//! was not full, and the head is written again; nothing before the last page is written again, and its hash is
//! taken on from what the head kept of it and its last chunk, which lies in that last page. A run is merged into
//! the one after it only when it is not more than twice as long, and the first run never is: so a value has a run
//! for about each doubling of its length, and a byte is copied again a number of times that grows with the
//! logarithm of the length. The head of the longest value a file can hold has room in the smallest page.
//!
//! **Reading one believes nothing.** [`Head::read`] holds the page to its checksum and to everything it says:
//! that the runs are of pages and come to the value's length, and that the hash has kept one value for each bit set
//! in the number of chunks before the last. What it cannot say is that the runs hold what the hash says, which
//! is the value's to say when it is read, or that the head is the value's, which is its cell's length and hash.

use crate::hash::{Blake3, CHUNK, Hash128};
use crate::leaf::Limits;
use crate::page::{self, Kind};
use crate::seq::Seq;
use crate::{Malformed, PageNumber, u64_at};

/// Where the runs begin.
const RUNS: usize = page::Header::BYTES + 8 + 16;

/// How many bytes a run is.
const RUN: usize = 2 * PageNumber::BYTES;

/// How many bytes a chaining value is.
const CHAINING: usize = 32;

/// Pages one after another that hold some of a value's bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Run {
    /// The first.
    pub page: PageNumber,
    /// How many: at least one, and none past the last page a file can have.
    pub pages: u64,
}

impl Run {
    /// Whether it could be one: some pages, none of them the file's first, and none past the last.
    fn is_one(self) -> bool {
        self.page.get() > 0
            && self.pages > 0
            && self.page.get().checked_add(self.pages).is_some_and(|end| end <= 1 << 48)
    }
}

/// How many chunks of a value of `len` bytes come before its last: what [`Blake3::before_the_last_chunk`] says of it.
#[must_use]
pub const fn chunks_before_the_last(len: u64) -> u64 {
    len.saturating_sub(1) / CHUNK as u64
}

/// Why a head was not written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// The page has no room for it.
    Full,
    /// It is not a head: no runs, a run of no pages, in the file's first page or past its last, runs that do not
    /// come to the length, a value a cell could hold, or a hash that has not kept one value for each bit set in the
    /// number of chunks before the last.
    NotAHead,
}

/// How many bytes a head of `runs` runs and `stack` chaining values takes.
fn bytes(runs: usize, stack: usize) -> usize {
    RUNS + RUN * runs + CHAINING * stack
}

/// Whether a value of `len` bytes may lie in `runs` of pages of `size` bytes and be given a head.
fn holds(size: usize, len: u64, runs: impl Iterator<Item = Run>) -> bool {
    let mut pages = 0u64;
    let mut any = false;
    for run in runs {
        if !run.is_one() {
            return false;
        }
        let Some(more) = pages.checked_add(run.pages) else { return false };
        (pages, any) = (more, true);
    }
    any && len > Limits::of(size).value as u64 && pages == len.div_ceil(size as u64)
}

/// Write the head of a value of `len` bytes that hash to `hash`, which lies in `runs`, and whose hash made `stack` of
/// its chunks before the last, into `page`, as the commit `stamp` writes it. What the page held is gone, and its
/// checksum is what is answered.
///
/// # Errors
///
/// [`Refused::NotAHead`] if it is not one; [`Refused::Full`] if it does not fit the page, or the page is longer than
/// one can be. The page's bytes are then anything.
pub fn write(
    page: &mut [u8],
    stamp: Seq,
    len: u64,
    hash: Hash128,
    runs: &[Run],
    stack: &[[u8; CHAINING]],
) -> Result<u32, Refused> {
    write_by(page, stamp, len, hash, runs, stack, crate::hash::crc32c)
}

/// [`write()`], with CRC32C taken by `sum`: a function that gives what [`crate::hash::crc32c`] gives, on every input.
///
/// # Errors
///
/// As [`write()`].
pub fn write_by(
    page: &mut [u8],
    stamp: Seq,
    len: u64,
    hash: Hash128,
    runs: &[Run],
    stack: &[[u8; CHAINING]],
    sum: impl Fn(u32, &[u8]) -> u32,
) -> Result<u32, Refused> {
    let size = page.len();
    if !holds(size, len, runs.iter().copied()) || stack.len() != chunks_before_the_last(len).count_ones() as usize {
        return Err(Refused::NotAHead);
    }
    if size > 1 << 16 || bytes(runs.len(), stack.len()) > size {
        return Err(Refused::Full);
    }
    page.fill(0);
    page[16..24].copy_from_slice(&len.to_le_bytes());
    page[24..40].copy_from_slice(&hash);
    let mut at = RUNS;
    for run in runs {
        page[at..at + PageNumber::BYTES].copy_from_slice(&run.page.to_bytes());
        let pages = PageNumber::new(run.pages).expect("a run is within the file");
        page[at + PageNumber::BYTES..at + RUN].copy_from_slice(&pages.to_bytes());
        at += RUN;
    }
    for chaining in stack {
        page[at..at + CHAINING].copy_from_slice(chaining);
        at += CHAINING;
    }
    let entries = u16::try_from(runs.len()).map_err(|_| Refused::Full)?;
    page::Header { kind: Kind::Head, entries, stamp }.write(page).expect("a page that holds a head holds a header");
    Ok(page::seal_by(page, sum).expect("and so can be sealed"))
}

/// A head, read from a page.
#[derive(Clone, Copy, Debug)]
pub struct Head<'p> {
    page: &'p [u8],
    header: page::Header,
}

impl<'p> Head<'p> {
    /// The head `page` is, if all of it is to be believed: its checksum is its bytes', and it says what a head says.
    ///
    /// # Errors
    ///
    /// What [`page::check`] refuses; [`Malformed::NotA`] for a page of another kind; [`Malformed::OutOfPage`] for runs
    /// or chaining values that do not lie within the page; [`Malformed::Reserved`] for what is no head, as
    /// [`Refused::NotAHead`] says, or a byte after the last chaining value that is not zero.
    pub fn read(page: &'p [u8]) -> Result<Head<'p>, Malformed> {
        let header = page::check(page)?;
        if header.kind != Kind::Head {
            return Err(Malformed::NotA(Kind::Head));
        }
        let head = Head { page, header };
        let end = bytes(head.runs_len(), head.stack_len());
        if end > page.len() || page.len() > 1 << 16 {
            return Err(Malformed::OutOfPage);
        }
        if !holds(page.len(), head.len(), head.runs()) || page[end..].iter().any(|byte| *byte != 0) {
            return Err(Malformed::Reserved);
        }
        Ok(head)
    }

    /// The page's header.
    #[must_use]
    pub fn header(&self) -> page::Header {
        self.header
    }

    /// How many bytes the value is.
    #[must_use]
    pub fn len(&self) -> u64 {
        u64_at(self.page, 16)
    }

    /// Whether it is of no bytes, which no head is.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What the value hashes to.
    #[must_use]
    pub fn hash(&self) -> Hash128 {
        let mut hash = [0; 16];
        hash.copy_from_slice(&self.page[24..40]);
        hash
    }

    fn runs_len(&self) -> usize {
        usize::from(self.header.entries)
    }

    fn stack_len(&self) -> usize {
        chunks_before_the_last(self.len()).count_ones() as usize
    }

    /// Where the value lies, in the order of its bytes.
    pub fn runs(&self) -> impl Iterator<Item = Run> + '_ {
        (0..self.runs_len()).map(|nth| {
            let at = RUNS + RUN * nth;
            let number = |at: usize| {
                let mut bytes = [0; PageNumber::BYTES];
                bytes.copy_from_slice(&self.page[at..at + PageNumber::BYTES]);
                PageNumber::from_bytes(bytes)
            };
            Run { page: number(at), pages: number(at + PageNumber::BYTES).get() }
        })
    }

    /// What the hash made of the value's chunks before its last, largest first: what [`Blake3::resumed`] takes.
    pub fn stack(&self) -> impl Iterator<Item = [u8; CHAINING]> + '_ {
        let from = RUNS + RUN * self.runs_len();
        (0..self.stack_len()).map(move |nth| {
            let mut chaining = [0; CHAINING];
            chaining.copy_from_slice(&self.page[from + CHAINING * nth..from + CHAINING * (nth + 1)]);
            chaining
        })
    }

    /// The value's hash as it was before its last chunk, to be given that chunk's bytes, which begin
    /// [`CHUNK`] bytes times the chunks before it into the value: the bytes from there to its end.
    #[must_use]
    pub fn resumed(&self) -> Blake3 {
        let chunks = chunks_before_the_last(self.len());
        let mut stack = [[0; CHAINING]; 64];
        let mut held = 0;
        for chaining in self.stack() {
            stack[held] = chaining;
            held += 1;
        }
        Blake3::resumed(chunks, &stack[..held]).expect("a head read keeps one value for each bit")
    }
}

#[cfg(test)]
mod tests {
    use super::{CHAINING, Head, Refused, Run, chunks_before_the_last, write};
    use crate::hash::{Blake3, CHUNK};
    use crate::page::{self, Kind};
    use crate::seq::Seq;
    use crate::{Malformed, PageNumber};

    /// A page of 4 KiB, the smallest a file has.
    const PAGE: usize = 4096;

    fn run(page: u64, pages: u64) -> Run {
        Run { page: PageNumber::new(page).expect("it is a page"), pages }
    }

    /// A value of 9,000 bytes in three runs of a page each, at 40, at 7 and at 100, of which it fills the first 808
    /// bytes of the last. Eight chunks come before its last, so the hash kept one value.
    #[rustfmt::skip]
    const GOLDEN: [u8; 108] = [
        3, 0, 3, 0,                                     // a head of three runs
        0, 0, 0, 0,                                     // its checksum, filled in below
        9, 0, 0, 0, 2, 0, 0, 0,                         // written by place 9 of epoch 2
        0x28, 0x23, 0, 0, 0, 0, 0, 0,                   // 9,000 bytes
        0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A, // that hash to this
        0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A, 0x5A,
        40, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0,            // one page from 40
        7, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0,             // one from 7
        100, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0,           // one from 100
        0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, // the chaining value of the eight chunks before the last
        0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1,
        0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1,
        0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1, 0xC1,
    ];

    const RUNS: [Run; 3] = [
        Run { page: page_number(40), pages: 1 },
        Run { page: page_number(7), pages: 1 },
        Run { page: page_number(100), pages: 1 },
    ];

    const fn page_number(number: u64) -> PageNumber {
        match PageNumber::new(number) {
            Some(page) => page,
            None => panic!("it is a page"),
        }
    }

    /// The checksum of the page those bytes begin and zeros fill out.
    const SUM: u32 = 0x7D1E_7044;

    fn golden() -> [u8; PAGE] {
        let mut page = [0; PAGE];
        page[..GOLDEN.len()].copy_from_slice(&GOLDEN);
        page[4..8].copy_from_slice(&SUM.to_le_bytes());
        page
    }

    #[test]
    fn the_bytes_of_a_head() {
        let mut page = [0xEE; PAGE];
        let written = write(&mut page, Seq::new(2, 9), 9_000, [0x5A; 16], &RUNS, &[[0xC1; CHAINING]]);
        assert_eq!(written, Ok(SUM));
        assert_eq!(page, golden());
        let head = Head::read(&page).expect("it is a head");
        assert_eq!(head.header(), page::Header { kind: Kind::Head, entries: 3, stamp: Seq::new(2, 9) });
        assert_eq!((head.len(), head.is_empty(), head.hash()), (9_000, false, [0x5A; 16]));
        assert!(head.runs().eq(RUNS));
        assert!(head.stack().eq([[0xC1; CHAINING]]));
    }

    /// A head of a value hashed in pieces gives back the hash: resumed and given the value's last chunk, it is
    /// the hash of all of it.
    #[test]
    fn a_head_resumed_and_given_the_last_chunk_is_the_hash_of_the_value() {
        let value: [u8; 3 * PAGE + 5] = core::array::from_fn(|at| (at * 31 % 251) as u8);
        for len in [PAGE / 4 + 1, 2 * CHUNK, 2 * CHUNK + 1, PAGE, 3 * PAGE + 5] {
            let mut hash = Blake3::new();
            hash.update(&value[..len]);
            let (chunks, stack) = hash.before_the_last_chunk();
            assert_eq!(chunks, chunks_before_the_last(len as u64));
            let mut kept = [[0; CHAINING]; 8];
            let held = stack.zip(&mut kept).map(|(chaining, into)| *into = chaining).count();
            let mut page = [0; PAGE];
            let runs = [run(9, (len as u64).div_ceil(PAGE as u64))];
            write(&mut page, Seq::NONE, len as u64, hash.finish_128(), &runs, &kept[..held]).expect("it is a head");
            let head = Head::read(&page).expect("it is a head");
            let mut resumed = head.resumed();
            resumed.update(&value[chunks as usize * CHUNK..len]);
            assert_eq!(resumed.finish_128(), Blake3::of(&value[..len]), "{len}");
        }
    }

    /// The head of the longest value a file can hold, in more runs than merging leaves it, fits the smallest page.
    /// It is of every page of the file but its first and the head's, 2^48 - 2 of them: so 2^50 - 9 chunks come
    /// before its last, and the hash keeps 49 values. Runs each more than twice as long as the next are fewer than
    /// fifty; these are 52.
    #[test]
    fn the_head_of_the_longest_value_fits_the_smallest_page() {
        let pages = (1u64 << 48) - 2;
        let len = pages * PAGE as u64;
        let held = chunks_before_the_last(len).count_ones() as usize;
        assert_eq!(held, 49);
        let stack = [[0; CHAINING]; 49];
        let mut runs: [Run; 52] = core::array::from_fn(|nth| run(1 + nth as u64, 1));
        runs[51].pages = pages - 51;
        let mut page = [0; PAGE];
        assert_eq!(write(&mut page, Seq::NONE, len, [0; 16], &runs, &stack).map(|_| ()), Ok(()));
        assert!(Head::read(&page).is_ok_and(|head| head.runs().eq(runs) && head.stack().count() == 49));
        // Far more runs than that is no room.
        let many: [Run; 400] = core::array::from_fn(|nth| run(1 + nth as u64, 1));
        assert_eq!(
            write(&mut page, Seq::NONE, 400 * PAGE as u64, [0; 16], &many, &[[0; CHAINING]; 8]),
            Err(Refused::Full)
        );
    }

    /// A head whose runs and chaining values end at the page's last byte is written and read: 330 runs and three
    /// chaining values come to 4,096 bytes. One more byte would not fit, and is refused for that.
    #[test]
    fn a_head_that_fills_its_page_to_the_last_byte_is_written_and_read() {
        // 769 pages, so 3,073 chunks before the last, which has three bits set.
        let len = 3_073 * CHUNK as u64 + 1;
        assert_eq!(chunks_before_the_last(len).count_ones(), 3);
        let mut runs: [Run; 331] = core::array::from_fn(|nth| run(1 + nth as u64, 1));
        runs[329] = run(1_000, 440);
        let stack = [[0xC1; CHAINING]; 3];
        let mut page = [0xEE; PAGE];
        assert!(write(&mut page, Seq::NONE, len, [0x5A; 16], &runs[..330], &stack).is_ok());
        let head = Head::read(&page).expect("it is a head");
        assert!(head.runs().eq(runs[..330].iter().copied()) && head.stack().eq(stack));
        // The same pages in one run more.
        (runs[329].pages, runs[330]) = (439, run(2_000, 1));
        assert_eq!(write(&mut page, Seq::NONE, len, [0x5A; 16], &runs, &stack), Err(Refused::Full));
    }

    /// The head of a value in a page of 64 KiB, the largest a page is, is written and read. A page longer than
    /// that is no head's, whatever it holds.
    #[test]
    fn a_page_of_64_kib_holds_a_head_and_a_longer_one_does_not() {
        const LARGEST: usize = 1 << 16;
        let stack = |len: u64| &[[0xC1; CHAINING]; 8][..chunks_before_the_last(len).count_ones() as usize];
        let len = 3 * LARGEST as u64 - 100;
        let mut page = [0; LARGEST];
        assert!(write(&mut page, Seq::NONE, len, [0x5A; 16], &[run(1, 3)], stack(len)).is_ok());
        assert!(Head::read(&page).is_ok_and(|head| head.len() == len && head.runs().eq([run(1, 3)])));
        // A value of one page either way, longer than a cell holds in either.
        let len = 40_000;
        let mut longer = [0; 2 * LARGEST];
        assert_eq!(write(&mut longer, Seq::NONE, len, [0x5A; 16], &[run(1, 1)], stack(len)), Err(Refused::Full));
        write(&mut page, Seq::NONE, len, [0x5A; 16], &[run(1, 1)], stack(len)).expect("it is a head");
        assert!(Head::read(&page).is_ok());
        longer[..LARGEST].copy_from_slice(&page);
        page::seal(&mut longer).expect("it is long enough");
        assert_eq!(Head::read(&longer).err(), Some(Malformed::OutOfPage));
    }

    #[test]
    fn what_is_no_head_is_not_written() {
        let kept = [[0; CHAINING]];
        let one = |runs: &[Run], len: u64, stack: &[[u8; CHAINING]]| {
            write(&mut [0; PAGE], Seq::NONE, len, [0; 16], runs, stack).err()
        };
        assert_eq!(one(&RUNS, 9_000, &kept), None);
        type Case<'c> = (&'c str, &'c [Run], u64, &'c [[u8; CHAINING]]);
        let cases: [Case<'_>; 7] = [
            ("no runs", &[], 9_000, &kept),
            ("a run of no pages", &[RUNS[0], RUNS[1], run(100, 0), run(101, 1)], 9_000, &kept),
            ("a run in the file's first page", &[RUNS[0], RUNS[1], run(0, 1)], 9_000, &kept),
            ("a run past the file's last page", &[RUNS[0], run((1 << 48) - 1, 2)], 9_000, &kept),
            ("runs that do not come to the length", &RUNS, 5_000, &kept),
            ("a value a cell could hold", &[RUNS[0]], 1_024, &[]),
            ("a stack of another number of chunks", &RUNS, 9_000, &[]),
        ];
        for (what, runs, len, stack) in cases {
            assert_eq!(one(runs, len, stack), Some(Refused::NotAHead), "{what}");
        }
        // The last page there is: a run may end at it.
        assert_eq!(one(&[RUNS[0], RUNS[1], run((1 << 48) - 1, 1)], 9_000, &kept), None);
        assert_eq!(write(&mut [0; 80], Seq::NONE, 9_000, [0; 16], &[run(1, 113)], &kept), Err(Refused::Full));
    }

    /// With its checksum made right again, so that what is wrong with it is what it is refused for.
    fn sealed(mut page: [u8; PAGE]) -> [u8; PAGE] {
        page::seal(&mut page).expect("it is long enough");
        page
    }

    #[test]
    fn what_is_not_a_head_is_refused_for_what_it_is() {
        let with = |at: usize, byte: u8| {
            let mut page = golden();
            page[at] = byte;
            sealed(page)
        };
        assert!(Head::read(&golden()).is_ok());
        let mut torn = golden();
        torn[50] ^= 1;
        assert!(matches!(Head::read(&torn).err(), Some(Malformed::Checksum { .. })));
        let refused = [
            ("a leaf", 0, 1, Malformed::NotA(Kind::Head)),
            ("runs past the page", 3, 0xFF, Malformed::OutOfPage),
            ("no runs", 2, 0, Malformed::Reserved),
            ("a run more than the length", 46, 2, Malformed::Reserved),
            ("a run of no pages", 70, 0, Malformed::Reserved),
            ("a run in the file's first page", 64, 0, Malformed::Reserved),
            ("a length the runs do not come to", 17, 0x33, Malformed::Reserved),
            ("a byte after the stack", 108, 1, Malformed::Reserved),
            ("a byte at the end of the page", PAGE - 1, 1, Malformed::Reserved),
        ];
        for (what, at, byte, why) in refused {
            assert_eq!(Head::read(&with(at, byte)).err(), Some(why), "{what}");
        }
        // Written for a page of another size, the same bytes are no head: its runs say pages of 4 KiB.
        assert_eq!(Head::read(&sealed_long()).err(), Some(Malformed::Reserved));
    }

    fn sealed_long() -> [u8; 2 * PAGE] {
        let mut page = [0; 2 * PAGE];
        page[..PAGE].copy_from_slice(&golden());
        page::seal(&mut page).expect("it is long enough");
        page
    }
}
