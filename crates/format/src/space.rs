//! What a commit says of the file's space: how far pages have been given out, which are free, which wait, and
//! which subtrees went whole and have not yet been read.
//!
//! A commit's free space is written whole after its trees, and named with its roots (`docs/design.md`, Free
//! space), so that a writer in any process, and a recovery, have it from the commit they build on.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..8 | the end: how many pages have been given out, the file's header page among them |
//! | 8..16 | how many free extents follow |
//! | 16..24 | how many waiting extents follow them |
//! | 24..32 | how many dropped subtrees follow those |
//! | 32.. | each free extent: its first page (8) and how many pages (8), in the order they lie in, no two touching |
//! | | each waiting extent: the commit that stopped using it (8), its first page (8) and how many pages (8), in order of commit and then of place |
//! | | each dropped subtree: the commit that dropped it (8), its root as a branch entry holds a child (50), and its level (1), in the order they were dropped |
//! | | zeros, to the end of the pages it was given |
//!
//! It is given its pages before it is written, as many as it needs as the space is then. Taking them can only
//! shorten an extent or use one up, so it never needs more, and the rest of its last page is zeros.
//!
//! Every extent has at least one page and lies before the end, and no free extent is page 0, the file's own. A
//! dropped subtree's root is a page, at a level of one or more.

use crate::branch::Child;
use crate::{Malformed, first, u64_at};

/// Pages one after another: the first, and how many.
pub type Extent = (u64, u64);

/// How many bytes come before the extents.
const HEAD: usize = 32;
/// How many bytes a free extent is.
const FREE: usize = 16;
/// How many bytes a waiting extent is.
const WAITING: usize = 24;
/// How many bytes a dropped subtree is.
const DROPPED: usize = 8 + Child::BYTES + 1;

/// How many bytes the space of a file with these many free extents, waiting extents and dropped subtrees is.
#[must_use]
pub const fn bytes(free: usize, waiting: usize, dropped: usize) -> usize {
    HEAD + free * FREE + waiting * WAITING + dropped * DROPPED
}

/// Write a file's space into `into`, which is at least [`bytes`] of the three counts long, zeros after it.
///
/// # Panics
///
/// If `into` is shorter, or what is given is not as [`read`] takes it: a reader refuses what a writer does not
/// write, so the writer is held to the same.
pub fn write(into: &mut [u8], end: u64, free: &[Extent], waiting: &[(u64, Extent)], dropped: &[(u64, Child, u8)]) {
    let len = bytes(free.len(), waiting.len(), dropped.len());
    assert!(into.len() >= len, "the space is the bytes it takes");
    into[len..].fill(0);
    into[..8].copy_from_slice(&end.to_le_bytes());
    into[8..16].copy_from_slice(&(free.len() as u64).to_le_bytes());
    into[16..24].copy_from_slice(&(waiting.len() as u64).to_le_bytes());
    into[24..32].copy_from_slice(&(dropped.len() as u64).to_le_bytes());
    let mut at = HEAD;
    for &(first, pages) in free {
        into[at..at + 8].copy_from_slice(&first.to_le_bytes());
        into[at + 8..at + 16].copy_from_slice(&pages.to_le_bytes());
        at += FREE;
    }
    for &(commit, (first, pages)) in waiting {
        into[at..at + 8].copy_from_slice(&commit.to_le_bytes());
        into[at + 8..at + 16].copy_from_slice(&first.to_le_bytes());
        into[at + 16..at + 24].copy_from_slice(&pages.to_le_bytes());
        at += WAITING;
    }
    for &(commit, child, level) in dropped {
        into[at..at + 8].copy_from_slice(&commit.to_le_bytes());
        child.write(&mut into[at + 8..at + 8 + Child::BYTES]);
        into[at + 8 + Child::BYTES] = level;
        at += DROPPED;
    }
    assert!(read(into).is_ok(), "a file's space is written only as it is read");
}

/// A file's space, read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Space<'s> {
    /// How many pages have been given out.
    pub end: u64,
    free: &'s [u8],
    waiting: &'s [u8],
    dropped: &'s [u8],
}

/// Read a file's space.
///
/// # Errors
///
/// [`Malformed::TooShort`] for fewer bytes than its counts say, [`Malformed::OverLimit`] for counts no bytes
/// could hold, and [`Malformed::Reserved`] for anything a writer does not write: a byte after the last subtree
/// that is not zero, an extent of no pages, page 0 free, an extent
/// that reaches past the end, free extents out of order or touching, waiting ones out of order, a dropped
/// subtree whose root is page 0 or that is at level 0.
pub fn read(bytes: &[u8]) -> Result<Space<'_>, Malformed> {
    let head = first::<HEAD>(bytes)?;
    let end = u64_at(head, 0);
    let count = |at: usize| usize::try_from(u64_at(head, at)).map_err(|_| Malformed::OverLimit);
    let (free, waiting, dropped) = (count(8)?, count(16)?, count(24)?);
    let needs = free
        .checked_mul(FREE)
        .and_then(|free| waiting.checked_mul(WAITING).and_then(|waiting| free.checked_add(waiting)))
        .and_then(|both| dropped.checked_mul(DROPPED).and_then(|dropped| both.checked_add(dropped)))
        .and_then(|all| all.checked_add(HEAD))
        .ok_or(Malformed::OverLimit)?;
    if bytes.len() < needs {
        return Err(Malformed::TooShort { needs, has: bytes.len() });
    }
    if bytes[needs..].iter().any(|byte| *byte != 0) {
        return Err(Malformed::Reserved);
    }
    let (free, rest) = bytes[HEAD..needs].split_at(free * FREE);
    let (waiting, dropped) = rest.split_at(waiting * WAITING);
    let space = Space { end, free, waiting, dropped };
    let within = |(first, pages): Extent| pages > 0 && first.checked_add(pages).is_some_and(|last| last <= end);
    let mut after = 1;
    for extent in space.free() {
        if !within(extent) || extent.0 < after {
            return Err(Malformed::Reserved);
        }
        // One past the next page after it: an extent that began there would touch this one.
        after = extent.0 + extent.1 + 1;
    }
    let mut before = (0, 0);
    for (commit, extent) in space.waiting() {
        if !within(extent) || extent.0 == 0 || (commit, extent.0) < before {
            return Err(Malformed::Reserved);
        }
        before = (commit, extent.0 + 1);
    }
    for (_, child, level) in space.dropped() {
        if child.page.get() == 0 || level == 0 {
            return Err(Malformed::Reserved);
        }
    }
    Ok(space)
}

impl<'s> Space<'s> {
    /// The free extents, in the order they lie in.
    pub fn free(&self) -> impl Iterator<Item = Extent> + 's {
        self.free.as_chunks::<FREE>().0.iter().map(|bytes| (u64_at(bytes, 0), u64_at(bytes, 8)))
    }

    /// The waiting extents, each with the commit that stopped using it, in order of commit and then of place.
    pub fn waiting(&self) -> impl Iterator<Item = (u64, Extent)> + 's {
        self.waiting
            .as_chunks::<WAITING>()
            .0
            .iter()
            .map(|bytes| (u64_at(bytes, 0), (u64_at(bytes, 8), u64_at(bytes, 16))))
    }

    /// The dropped subtrees, each with the commit that dropped it, its root and its level.
    pub fn dropped(&self) -> impl Iterator<Item = (u64, Child, u8)> + 's {
        self.dropped.as_chunks::<DROPPED>().0.iter().map(|bytes| {
            let root = bytes[8..8 + Child::BYTES].first_chunk::<{ Child::BYTES }>().expect("a child's bytes");
            (u64_at(bytes, 0), Child::read(root), bytes[8 + Child::BYTES])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Extent, bytes, read, write};
    use crate::branch::Child;
    use crate::seq::Seq;
    use crate::{Malformed, PageNumber};

    fn child(page: u64) -> Child {
        Child {
            page: PageNumber::new(page).expect("it is a page"),
            checksum: 0x0102_0304,
            stamp: Seq::new(1, 2),
            interval: Seq::new(1, 1),
            count: 5,
            hash: [0xAB; 16],
        }
    }

    const FREE: [Extent; 2] = [(3, 2), (9, 1)];
    const WAITING: [(u64, Extent); 3] = [(4, (6, 1)), (4, (12, 3)), (5, (2, 1))];

    #[test]
    fn the_bytes_of_a_file_s_space() {
        let dropped = [(5, child(7), 2)];
        let mut into = [0; bytes(2, 3, 1)];
        assert_eq!(into.len(), 32 + 2 * 16 + 3 * 24 + 59);
        write(&mut into, 20, &FREE, &WAITING, &dropped);
        let le = |value: u64| value.to_le_bytes();
        let mut expected = [0u8; 32 + 32 + 72 + 59];
        for (at, value) in [20, 2, 3, 1, 3, 2, 9, 1, 4, 6, 1, 4, 12, 3, 5, 2, 1, 5].into_iter().enumerate() {
            expected[at * 8..at * 8 + 8].copy_from_slice(&le(value));
        }
        // The dropped root as a branch entry holds it, then its level.
        let root = &mut expected[144..195];
        root[..6].copy_from_slice(&PageNumber::new(7).expect("it is a page").to_bytes());
        root[6..10].copy_from_slice(&0x0102_0304u32.to_le_bytes());
        root[10..18].copy_from_slice(&Seq::new(1, 2).to_bytes());
        root[18..26].copy_from_slice(&Seq::new(1, 1).to_bytes());
        root[26..34].copy_from_slice(&5u64.to_le_bytes());
        root[34..50].copy_from_slice(&[0xAB; 16]);
        root[50] = 2;
        assert_eq!(into, expected);
        let space = read(&into).expect("it is a space");
        assert_eq!(space.end, 20);
        assert!(space.free().eq(FREE));
        assert!(space.waiting().eq(WAITING));
        assert!(space.dropped().eq(dropped));
    }

    #[test]
    fn several_of_each_are_read_back_in_order() {
        let free = [(1, 1), (3, 2), (8, 4)];
        // A commit's waiting extents may lie one after another: what waits is not joined.
        let waiting = [(2, (6, 1)), (2, (7, 1)), (3, (13, 2)), (9, (16, 1))];
        let dropped = [(4, child(17), 1), (6, child(18), 3), (6, child(19), 2)];
        let mut into = [0; bytes(3, 4, 3)];
        write(&mut into, 20, &free, &waiting, &dropped);
        let space = read(&into).expect("it is a space");
        assert!(space.free().eq(free));
        assert!(space.waiting().eq(waiting));
        assert!(space.dropped().eq(dropped));
    }

    #[test]
    fn a_file_with_nothing_free_waiting_or_dropped_is_its_end_alone() {
        let mut into = [0; bytes(0, 0, 0)];
        write(&mut into, 1, &[], &[], &[]);
        let space = read(&into).expect("it is a space");
        assert_eq!((space.end, space.free().count(), space.waiting().count(), space.dropped().count()), (1, 0, 0, 0));
    }

    /// A file's space with one thing changed in its bytes.
    fn changed(change: impl Fn(&mut [u8])) -> Result<(), Malformed> {
        let mut into = [0; bytes(2, 3, 1)];
        write(&mut into, 20, &FREE, &WAITING, &[(5, child(7), 2)]);
        change(&mut into);
        read(&into).map(|_| ())
    }

    fn set(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn a_file_s_space_that_a_writer_would_not_write_is_refused() {
        assert_eq!(changed(|_| ()), Ok(()));
        // Its counts say more or fewer bytes than there are.
        assert_eq!(changed(|bytes| set(bytes, 8, 3)), Err(Malformed::TooShort { needs: 32 + 48 + 72 + 59, has: 195 }));
        assert_eq!(changed(|bytes| set(bytes, 24, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 16, u64::MAX)), Err(Malformed::OverLimit));
        assert_eq!(read(&[0; 31]), Err(Malformed::TooShort { needs: 32, has: 31 }));
        // A free extent of no pages, of page 0, past the end, out of order, or touching the one before.
        assert_eq!(changed(|bytes| set(bytes, 40, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 32, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 56, 12)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 56, 11)), Ok(()));
        assert_eq!(changed(|bytes| set(bytes, 48, 2)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 48, 5)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 48, 6)), Ok(()));
        assert_eq!(changed(|bytes| set(bytes, 0, 9)), Err(Malformed::Reserved));
        // A waiting extent of no pages, of page 0, past the end, or out of order.
        assert_eq!(changed(|bytes| set(bytes, 80, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 72, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 96, 18)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 96, 6)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 88, 3)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 112, 4)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, 112, 9)), Ok(()));
        // A dropped subtree whose root is page 0, or at level 0.
        assert_eq!(changed(|bytes| bytes[144..150].fill(0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| bytes[194] = 0), Err(Malformed::Reserved));
    }

    #[test]
    fn what_follows_the_last_subtree_is_zeros_to_the_end_of_its_pages() {
        let mut into = [0x5A; bytes(2, 0, 0) + 40];
        write(&mut into, 20, &FREE, &[], &[]);
        assert!(into[bytes(2, 0, 0)..].iter().all(|byte| *byte == 0));
        assert!(read(&into).is_ok_and(|space| space.free().eq(FREE)));
        into[bytes(2, 0, 0) + 39] = 1;
        assert_eq!(read(&into), Err(Malformed::Reserved));
    }

    #[test]
    #[should_panic(expected = "the bytes it takes")]
    fn a_writer_is_given_room_for_all_of_it() {
        let mut into = [0; bytes(2, 0, 0) - 1];
        write(&mut into, 20, &FREE, &[], &[]);
    }

    #[test]
    #[should_panic(expected = "written only as it is read")]
    fn a_writer_is_held_to_what_a_reader_takes() {
        let mut into = [0; bytes(2, 0, 0)];
        write(&mut into, 20, &[(3, 2), (5, 1)], &[], &[]);
    }
}
