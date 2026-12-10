//! What a commit says of the file's space: how far pages have been given out, which are free, which wait, and
//! which subtrees went whole and have not yet been read. It is said as a chain of pages, each a change.
//!
//! A commit's free space is said after its trees, and named with its roots (`docs/design.md`, Free space), so that
//! a writer in any process, and a recovery, have it from the commit they build on. Each commit writes what it
//! changed of the space, in pages each of which names the page before it in the chain, and now and then a commit
//! writes all of it, as a change from nothing, to begin the chain again. The space a commit says is what the
//! changes come to, from the chain's first page to the commit's last.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..16 | the page's header: its kind a space page, its entries zero, and its stamp the commit that wrote it |
//! | 16..22 | the page before it in the chain, or zero where it is the chain's first |
//! | 22..26 | that page's checksum, or zero |
//! | 26..34 | that page's stamp, or zero |
//! | 34..42 | the end after the commit: how many pages have been given out, the file's header page among them |
//! | 42..54 | how many entries each list has, two bytes each, in the order the lists follow |
//! | 54.. | the free extents that are free no longer: the first page (8) and how many pages (8) of each |
//! | | the free extents that are free now, the same |
//! | | the waiting extents that wait no longer: the commit that stopped using it (8), its first page (8) and how many pages (8) |
//! | | the waiting extents that wait now, the same |
//! | | the dropped subtrees that are dropped no longer: the commit that dropped it (8), its root as a branch entry holds a child (50), and its level (1) |
//! | | the dropped subtrees that are dropped now, the same |
//! | | zeros, to the end of the page |
//!
//! An entry that leaves a list was in it as the commit before said it, and one that joins it was not, so no entry
//! both leaves and joins, and a commit's change may be cut across pages anywhere: done one page after another,
//! they come to the same. What joins the dropped subtrees joins them at their end, in the order the pages say.
//!
//! Each free and each waiting list is in order, no entry twice: the free extents by their first page, the waiting
//! ones by commit and then first page. Every extent has at least one page and lies before the end, and none is page
//! 0, the file's own. A dropped subtree's root is a page, at a level of one or more.

use crate::branch::Child;
use crate::page::{self, Kind};
use crate::seq::Seq;
use crate::{Malformed, PageNumber, first, u16_at, u32_at, u64_at};

/// Pages one after another: the first, and how many.
pub type Extent = (u64, u64);

/// A dropped subtree: the commit that dropped it, its root, and its level.
pub type Dropped = (u64, Child, u8);

/// Where the lists begin.
pub const LISTS: usize = page::Header::BYTES + PageNumber::BYTES + 4 + 8 + 8 + 6 * 2;
/// How many bytes a free extent is.
const FREE: usize = 16;
/// How many bytes a waiting extent is.
const WAITING: usize = 24;
/// How many bytes a dropped subtree is.
const DROPPED: usize = 8 + Child::BYTES + 1;

/// The page before one in the chain, as the page after it names it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Before {
    /// Where it is.
    pub page: PageNumber,
    /// Its checksum.
    pub checksum: u32,
    /// Its stamp: the commit that wrote it.
    pub stamp: Seq,
}

/// What a commit changed of the space, or a part of it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Change<'c> {
    /// The end after the commit.
    pub end: u64,
    /// The free extents that are free no longer.
    pub free_out: &'c [Extent],
    /// The free extents that are free now.
    pub free_in: &'c [Extent],
    /// The waiting extents that wait no longer.
    pub waiting_out: &'c [(u64, Extent)],
    /// The waiting extents that wait now.
    pub waiting_in: &'c [(u64, Extent)],
    /// The dropped subtrees that are dropped no longer.
    pub dropped_out: &'c [Dropped],
    /// The dropped subtrees that are dropped now.
    pub dropped_in: &'c [Dropped],
}

impl<'c> Change<'c> {
    /// How many bytes its lists are.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        (self.free_out.len() + self.free_in.len()) * FREE
            + (self.waiting_out.len() + self.waiting_in.len()) * WAITING
            + (self.dropped_out.len() + self.dropped_in.len()) * DROPPED
    }

    /// How many pages of `page_size` bytes it is said in: one at least, which says the end alone where nothing else
    /// changed.
    #[must_use]
    pub const fn pages(&self, page_size: usize) -> usize {
        let room = page_size - LISTS;
        let mut pages = 0;
        let mut left = [
            (self.free_out.len(), FREE),
            (self.free_in.len(), FREE),
            (self.waiting_out.len(), WAITING),
            (self.waiting_in.len(), WAITING),
            (self.dropped_out.len(), DROPPED),
            (self.dropped_in.len(), DROPPED),
        ];
        // As [`Change::split`] fills them: each page as full as the next entry lets it be.
        loop {
            pages += 1;
            let mut used = 0;
            let mut list = 0;
            while list < left.len() {
                let (count, size) = left[list];
                let fit = (room - used) / size;
                let take = if count < fit { count } else { fit };
                used += take * size;
                left[list].0 = count - take;
                if left[list].0 > 0 {
                    break;
                }
                list += 1;
            }
            if list == left.len() {
                return pages;
            }
        }
    }

    /// What of it fills one page of `page_size` bytes, and the rest, if any is left: each list in order, as much of
    /// it as fits.
    #[must_use]
    pub fn split(&self, page_size: usize) -> (Change<'c>, Option<Change<'c>>) {
        let mut room = page_size - LISTS;
        fn cut<'c, T>(list: &'c [T], size: usize, room: &mut usize) -> (&'c [T], &'c [T]) {
            let at = list.len().min(*room / size);
            *room -= at * size;
            list.split_at(at)
        }
        let (free_out, free_out_rest) = cut(self.free_out, FREE, &mut room);
        let (free_in, free_in_rest) = cut(self.free_in, FREE, &mut room);
        let (waiting_out, waiting_out_rest) = cut(self.waiting_out, WAITING, &mut room);
        let (waiting_in, waiting_in_rest) = cut(self.waiting_in, WAITING, &mut room);
        let (dropped_out, dropped_out_rest) = cut(self.dropped_out, DROPPED, &mut room);
        let (dropped_in, dropped_in_rest) = cut(self.dropped_in, DROPPED, &mut room);
        let here = Change { end: self.end, free_out, free_in, waiting_out, waiting_in, dropped_out, dropped_in };
        let rest = Change {
            end: self.end,
            free_out: free_out_rest,
            free_in: free_in_rest,
            waiting_out: waiting_out_rest,
            waiting_in: waiting_in_rest,
            dropped_out: dropped_out_rest,
            dropped_in: dropped_in_rest,
        };
        (here, (rest.bytes() > 0).then_some(rest))
    }
}

/// Write a page of the chain into `page`, and say its checksum: what `change` says, stamped with the commit that
/// wrote it, naming the page before it.
///
/// # Panics
///
/// If the page does not hold it, or it is not as [`read`] takes it: a reader refuses what a writer does not write,
/// so the writer is held to the same.
pub fn write(page: &mut [u8], stamp: Seq, before: Option<Before>, change: &Change<'_>) -> u32 {
    write_by(page, stamp, before, change, crate::hash::crc32c)
}

/// [`write()`], with CRC32C taken by `sum`: a function that gives what [`crate::hash::crc32c`] gives, on every input.
///
/// # Panics
///
/// As [`write()`].
pub fn write_by(
    page: &mut [u8],
    stamp: Seq,
    before: Option<Before>,
    change: &Change<'_>,
    sum: impl Fn(u32, &[u8]) -> u32,
) -> u32 {
    assert!(page.len() >= LISTS + change.bytes(), "the page holds the change");
    page.fill(0);
    page::Header { kind: Kind::Space, entries: 0, stamp }.write(page).expect("a page holds a header");
    if let Some(before) = before {
        page[16..22].copy_from_slice(&before.page.to_bytes());
        page[22..26].copy_from_slice(&before.checksum.to_le_bytes());
        page[26..34].copy_from_slice(&before.stamp.to_bytes());
    }
    page[34..42].copy_from_slice(&change.end.to_le_bytes());
    let counts = [
        change.free_out.len(),
        change.free_in.len(),
        change.waiting_out.len(),
        change.waiting_in.len(),
        change.dropped_out.len(),
        change.dropped_in.len(),
    ];
    for (at, count) in counts.into_iter().enumerate() {
        let count = u16::try_from(count).expect("a page holds fewer");
        page[42 + 2 * at..44 + 2 * at].copy_from_slice(&count.to_le_bytes());
    }
    let mut at = LISTS;
    for &(first, pages) in change.free_out.iter().chain(change.free_in) {
        page[at..at + 8].copy_from_slice(&first.to_le_bytes());
        page[at + 8..at + 16].copy_from_slice(&pages.to_le_bytes());
        at += FREE;
    }
    for &(commit, (first, pages)) in change.waiting_out.iter().chain(change.waiting_in) {
        page[at..at + 8].copy_from_slice(&commit.to_le_bytes());
        page[at + 8..at + 16].copy_from_slice(&first.to_le_bytes());
        page[at + 16..at + 24].copy_from_slice(&pages.to_le_bytes());
        at += WAITING;
    }
    for &(commit, child, level) in change.dropped_out.iter().chain(change.dropped_in) {
        page[at..at + 8].copy_from_slice(&commit.to_le_bytes());
        child.write(&mut page[at + 8..at + 8 + Child::BYTES]);
        page[at + 8 + Child::BYTES] = level;
        at += DROPPED;
    }
    let checksum = page::seal_by(page, sum).expect("a page holds a header");
    assert!(read(page).is_ok(), "a page of the chain is written only as it is read");
    checksum
}

/// A page of the chain, read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Space<'s> {
    /// The commit that wrote it.
    pub stamp: Seq,
    /// The page before it, or none where it is the chain's first.
    pub before: Option<Before>,
    /// How many pages have been given out after the commit.
    pub end: u64,
    lists: [&'s [u8]; 6],
}

/// Read a page of the chain, held to its checksum.
///
/// # Errors
///
/// What [`page::check`] refuses; [`Malformed::NotA`] for a page of another kind; [`Malformed::OutOfPage`] for
/// lists that do not lie within the page; and [`Malformed::Reserved`] for anything a writer does not write: entries
/// in its header, a page before that is none with a checksum or a stamp, a byte after the last list that is not
/// zero, an extent of no pages, of page 0, or that reaches past the end, a free or a waiting list out of order or
/// with an entry twice, a dropped subtree whose root is page 0 or that is at level 0.
pub fn read(page: &[u8]) -> Result<Space<'_>, Malformed> {
    let header = page::check(page)?;
    if header.kind != Kind::Space {
        return Err(Malformed::NotA(Kind::Space));
    }
    let head = first::<LISTS>(page)?;
    let named = PageNumber::from_bytes(*head[16..22].first_chunk().expect("six bytes"));
    let (checksum, stamp) = (u32_at(head, 22), Seq::from_bytes(u64_at(head, 26).to_le_bytes()));
    let before = match named.get() {
        0 if checksum != 0 || stamp != Seq::NONE => return Err(Malformed::Reserved),
        0 => None,
        _ => Some(Before { page: named, checksum, stamp }),
    };
    if header.entries != 0 {
        return Err(Malformed::Reserved);
    }
    let end = u64_at(head, 34);
    let sizes = [FREE, FREE, WAITING, WAITING, DROPPED, DROPPED];
    let mut lists: [&[u8]; 6] = [&[]; 6];
    let mut at = LISTS;
    for (list, size) in sizes.into_iter().enumerate() {
        let bytes = usize::from(u16_at(head, 42 + 2 * list)) * size;
        lists[list] = page.get(at..at + bytes).ok_or(Malformed::OutOfPage)?;
        at += bytes;
    }
    if page[at..].iter().any(|byte| *byte != 0) {
        return Err(Malformed::Reserved);
    }
    let space = Space { stamp: header.stamp, before, end, lists };
    let within =
        |(first, pages): Extent| first > 0 && pages > 0 && first.checked_add(pages).is_some_and(|last| last <= end);
    for free in [lists[0], lists[1]].map(Space::extents) {
        let mut after = 0;
        for extent in free {
            if !within(extent) || extent.0 < after {
                return Err(Malformed::Reserved);
            }
            after = extent.0 + 1;
        }
    }
    for waiting in [lists[2], lists[3]].map(Space::waiting) {
        let mut after = (0, 0);
        for (commit, extent) in waiting {
            if !within(extent) || (commit, extent.0) < after {
                return Err(Malformed::Reserved);
            }
            after = (commit, extent.0 + 1);
        }
    }
    for (_, child, level) in space.dropped_out().chain(space.dropped_in()) {
        if child.page.get() == 0 || level == 0 {
            return Err(Malformed::Reserved);
        }
    }
    Ok(space)
}

impl<'s> Space<'s> {
    fn extents(bytes: &'s [u8]) -> impl Iterator<Item = Extent> + 's {
        bytes.as_chunks::<FREE>().0.iter().map(|bytes| (u64_at(bytes, 0), u64_at(bytes, 8)))
    }

    fn waiting(bytes: &'s [u8]) -> impl Iterator<Item = (u64, Extent)> + 's {
        bytes.as_chunks::<WAITING>().0.iter().map(|bytes| (u64_at(bytes, 0), (u64_at(bytes, 8), u64_at(bytes, 16))))
    }

    fn dropped(bytes: &'s [u8]) -> impl Iterator<Item = Dropped> + 's {
        bytes.as_chunks::<DROPPED>().0.iter().map(|bytes| {
            let root = bytes[8..8 + Child::BYTES].first_chunk::<{ Child::BYTES }>().expect("a child's bytes");
            (u64_at(bytes, 0), Child::read(root), bytes[8 + Child::BYTES])
        })
    }

    /// The free extents that are free no longer, in the order they lie in.
    pub fn free_out(&self) -> impl Iterator<Item = Extent> + 's {
        Self::extents(self.lists[0])
    }

    /// The free extents that are free now, in the order they lie in.
    pub fn free_in(&self) -> impl Iterator<Item = Extent> + 's {
        Self::extents(self.lists[1])
    }

    /// The waiting extents that wait no longer, in order of commit and then of place.
    pub fn waiting_out(&self) -> impl Iterator<Item = (u64, Extent)> + 's {
        Self::waiting(self.lists[2])
    }

    /// The waiting extents that wait now, in order of commit and then of place.
    pub fn waiting_in(&self) -> impl Iterator<Item = (u64, Extent)> + 's {
        Self::waiting(self.lists[3])
    }

    /// The dropped subtrees that are dropped no longer.
    pub fn dropped_out(&self) -> impl Iterator<Item = Dropped> + 's {
        Self::dropped(self.lists[4])
    }

    /// The dropped subtrees that are dropped now, in the order they join the list.
    pub fn dropped_in(&self) -> impl Iterator<Item = Dropped> + 's {
        Self::dropped(self.lists[5])
    }
}

#[cfg(test)]
mod tests {
    use super::{Before, Change, Extent, LISTS, read, write};
    use crate::branch::Child;
    use crate::page::{self, Kind};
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

    const BEFORE: Before =
        Before { page: PageNumber::new(5).expect("a page"), checksum: 0x0A0B_0C0D, stamp: Seq::new(1, 6) };
    const FREE_OUT: [Extent; 1] = [(3, 2)];
    const FREE_IN: [Extent; 2] = [(4, 1), (9, 1)];
    const WAITING_IN: [(u64, Extent); 2] = [(4, (6, 1)), (4, (12, 3))];

    fn change<'c>(dropped: &'c [super::Dropped]) -> Change<'c> {
        Change {
            end: 20,
            free_out: &FREE_OUT,
            free_in: &FREE_IN,
            waiting_out: &[(2, (2, 1))],
            waiting_in: &WAITING_IN,
            dropped_out: &[],
            dropped_in: dropped,
        }
    }

    #[test]
    fn the_bytes_of_a_page_of_the_chain() {
        let dropped = [(5, child(7), 2)];
        let mut page = [0x5A; 512];
        let checksum = write(&mut page, Seq::new(1, 7), Some(BEFORE), &change(&dropped));
        let mut expected = [0u8; 512];
        page::Header { kind: Kind::Space, entries: 0, stamp: Seq::new(1, 7) }.write(&mut expected).expect("room");
        expected[16..22].copy_from_slice(&[5, 0, 0, 0, 0, 0]);
        expected[22..26].copy_from_slice(&0x0A0B_0C0Du32.to_le_bytes());
        expected[26..34].copy_from_slice(&Seq::new(1, 6).to_bytes());
        expected[34..42].copy_from_slice(&20u64.to_le_bytes());
        // One free out, two in, one waiting out, two in, no dropped out, one in.
        expected[42..54].copy_from_slice(&[1, 0, 2, 0, 1, 0, 2, 0, 0, 0, 1, 0]);
        let words = [3, 2, 4, 1, 9, 1, 2, 2, 1, 4, 6, 1, 4, 12, 3, 5];
        for (at, word) in words.into_iter().enumerate() {
            expected[LISTS + at * 8..LISTS + at * 8 + 8].copy_from_slice(&u64::to_le_bytes(word));
        }
        // The dropped root as a branch entry holds it, then its level.
        let root = &mut expected[LISTS + 128..LISTS + 128 + 51];
        root[..6].copy_from_slice(&PageNumber::new(7).expect("it is a page").to_bytes());
        root[6..10].copy_from_slice(&0x0102_0304u32.to_le_bytes());
        root[10..18].copy_from_slice(&Seq::new(1, 2).to_bytes());
        root[18..26].copy_from_slice(&Seq::new(1, 1).to_bytes());
        root[26..34].copy_from_slice(&5u64.to_le_bytes());
        root[34..50].copy_from_slice(&[0xAB; 16]);
        root[50] = 2;
        assert_eq!(page::seal(&mut expected), Ok(checksum));
        assert_eq!(page, expected);
        assert_eq!(LISTS, 54);
        let space = read(&page).expect("it is a page of the chain");
        assert_eq!((space.stamp, space.before, space.end), (Seq::new(1, 7), Some(BEFORE), 20));
        assert!(space.free_out().eq(FREE_OUT));
        assert!(space.free_in().eq(FREE_IN));
        assert!(space.waiting_out().eq([(2, (2, 1))]));
        assert!(space.waiting_in().eq(WAITING_IN));
        assert_eq!(space.dropped_out().count(), 0);
        assert!(space.dropped_in().eq(dropped));
    }

    #[test]
    fn a_chain_s_first_page_names_none_and_a_change_of_nothing_says_the_end() {
        let mut page = [0; 128];
        write(&mut page, Seq::new(1, 1), None, &Change { end: 9, ..Change::default() });
        let space = read(&page).expect("it is a page of the chain");
        assert_eq!((space.before, space.end, space.free_in().count()), (None, 9, 0));
        assert!(page[16..34].iter().all(|byte| *byte == 0));
    }

    /// A page of the chain with one thing changed in its bytes, sealed again.
    fn changed(edit: impl Fn(&mut [u8])) -> Result<(), Malformed> {
        let dropped = [(5, child(7), 2)];
        let mut page = [0; 512];
        write(&mut page, Seq::new(1, 7), Some(BEFORE), &change(&dropped));
        edit(&mut page);
        page::seal(&mut page).expect("room");
        read(&page).map(|_| ())
    }

    fn set(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn a_page_of_the_chain_that_a_writer_would_not_write_is_refused() {
        assert_eq!(changed(|_| ()), Ok(()));
        // Of another kind, with entries in its header, or naming no page before with a checksum or a stamp.
        assert_eq!(changed(|bytes| bytes[0] = 1), Err(Malformed::NotA(Kind::Space)));
        assert_eq!(changed(|bytes| bytes[2] = 1), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| bytes[16] = 0), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| bytes[16..26].fill(0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| bytes[16..34].fill(0)), Ok(()));
        // Its counts say more than the page holds, or fewer than its bytes.
        assert_eq!(changed(|bytes| bytes[42..44].copy_from_slice(&u16::MAX.to_le_bytes())), Err(Malformed::OutOfPage));
        assert_eq!(changed(|bytes| bytes[52] = 0), Err(Malformed::Reserved));
        // A free extent of no pages, of page 0, past the end, out of order, or twice.
        assert_eq!(changed(|bytes| set(bytes, LISTS + 8, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 40, 12)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 40, 11)), Ok(()));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 32, 3)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 32, 4)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 32, 5)), Ok(()));
        assert_eq!(changed(|bytes| set(bytes, 34, 9)), Err(Malformed::Reserved));
        // A waiting extent of no pages, of page 0, out of order, or twice.
        assert_eq!(changed(|bytes| set(bytes, LISTS + 64, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 56, 0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 96, 3)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 104, 6)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| set(bytes, LISTS + 104, 7)), Ok(()));
        // A dropped subtree whose root is page 0, or at level 0.
        assert_eq!(changed(|bytes| bytes[LISTS + 128..LISTS + 134].fill(0)), Err(Malformed::Reserved));
        assert_eq!(changed(|bytes| bytes[LISTS + 178] = 0), Err(Malformed::Reserved));
        // Anything after the last list.
        assert_eq!(changed(|bytes| bytes[511] = 1), Err(Malformed::Reserved));
    }

    #[test]
    fn a_page_of_the_chain_is_held_to_its_checksum() {
        let mut page = [0; 128];
        write(&mut page, Seq::new(1, 1), None, &Change { end: 9, ..Change::default() });
        page[40] ^= 1;
        assert!(matches!(read(&page), Err(Malformed::Checksum { .. })));
    }

    #[test]
    fn a_change_is_split_into_pages_each_as_full_as_it_lets_it_be() {
        let free: [Extent; 20] = core::array::from_fn(|at| (2 * at as u64 + 1, 1));
        let waiting: [(u64, Extent); 7] = core::array::from_fn(|at| (3, (2 * at as u64 + 2, 1)));
        let whole = Change { end: 50, free_in: &free, waiting_in: &waiting, ..Change::default() };
        // 64 bytes after the lists' start: four free extents a page, then two of the waiting ones with what is left.
        let size = LISTS + 64;
        let mut seen = (0, 0, 0);
        let mut left = Some(whole);
        while let Some(part) = left {
            let (here, rest) = part.split(size);
            assert!(here.bytes() <= 64 && here.bytes() > 0, "{here:?}");
            assert_eq!(here.end, 50);
            seen = (seen.0 + 1, seen.1 + here.free_in.len(), seen.2 + here.waiting_in.len());
            left = rest;
        }
        assert_eq!(seen, (5 + 4, 20, 7));
        assert_eq!(whole.pages(size), 9);
        assert_eq!(Change::default().pages(size), 1);
        assert_eq!(Change { free_in: &free[..4], ..Change::default() }.pages(size), 1);
        assert_eq!(Change { free_in: &free[..5], ..Change::default() }.pages(size), 2);
    }

    #[test]
    #[should_panic(expected = "the page holds the change")]
    fn a_writer_is_given_room_for_all_of_it() {
        let mut page = [0; LISTS + 15];
        write(&mut page, Seq::new(1, 1), None, &Change { end: 9, free_in: &[(3, 1)], ..Change::default() });
    }

    #[test]
    #[should_panic(expected = "written only as it is read")]
    fn a_writer_is_held_to_what_a_reader_takes() {
        let mut page = [0; 128];
        write(&mut page, Seq::new(1, 1), None, &Change { end: 9, free_in: &[(5, 1), (3, 1)], ..Change::default() });
    }
}
