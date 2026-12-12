//! A leaf: keys in order, and what is under each.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..16 | the page's header, its kind a leaf and its entries the number of cells |
//! | 16..18 | how long the prefix is |
//! | 18..18+p | the prefix: the bytes every key of the leaf begins with, stored once |
//! | then | a slot for each cell, in the order of their keys: where the cell begins, from the head of the page |
//! | ... | nothing |
//! | to the end | the cells, each wherever it was put |
//!
//! A cell is a key's bytes after the prefix, and a value:
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0 | bit 0: the key goes on elsewhere. Bit 1: the value is elsewhere. Bit 2: the value is elsewhere and has a head ([`crate::head`]). The rest zero |
//! | 1..3 | how many bytes of the key are here |
//! | 3..5 | how many bytes of the value are here: none, if it is elsewhere |
//! | then | those bytes of the key; a [`Spill`] for the rest of it, if it goes on; and those bytes of the value, or a [`Spill`] for all of it |
//!
//! **Nothing is too long.** A key of any length is a key: what of it does not fit here lies in pages of its own,
//! as a big value does, and the cell says where and what those bytes hash to. So that two cells always fit a page,
//! a prefix is at most an eighth of a page, and a cell keeps at most an eighth of a page of a key and a quarter
//! of a page of a value ([`Limits`]).
//!
//! **A leaf has one way to be written.** A key goes on elsewhere only when the cell holds all of a key a cell
//! may, and a value is elsewhere only when it is more than a cell may hold. So two leaves of the same keys and
//! values under the same prefix are the same bytes but for where their cells lie.
//!
//! **Reading one believes nothing, and pays for what it reads.** [`Leaf::open`] holds the header, the prefix and
//! the slots to the page, and [`Leaf::cell`] holds one cell to it when that cell is asked for: a search touches a
//! few. Neither looks at the page's checksum. [`Leaf::whole`] does, and holds every cell: it is for whoever
//! decides a page is to be believed, which is the page store's to say and not every reader's to pay. No bytes
//! make any of them panic or look outside the page. What none says is that the keys are in order, that no two
//! cells lie over each other, or that a spill's pages hold what its hash says, which is more than this page
//! knows or more than a reader needs.

use crate::hash::Hash128;
use crate::page::{self, Kind};
use crate::seq::Seq;
use crate::{Malformed, PageNumber, u16_at};

/// Where a leaf's prefix begins.
const PREFIX: usize = page::Header::BYTES + 2;

/// How many bytes a cell is before its key.
const CELL: usize = 5;

const KEY_SPILLS: u8 = 1 << 0;
const VALUE_SPILLS: u8 = 1 << 1;
const VALUE_HAS_HEAD: u8 = 1 << 2;

/// Bytes that lie in pages of their own: all of a big value, or what of a long key a cell does not hold.
///
/// They are `len` bytes in whole pages one after another from `page`, the last page filled out with zeros; or, of a
/// value that has a head, in the runs the head at `page` lists.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spill {
    /// How many bytes there are.
    pub len: u64,
    /// The first page they lie in, or their head.
    pub page: PageNumber,
    /// What they hash to.
    pub hash: Hash128,
    /// Whether `page` is their head, which says where they lie ([`crate::head`]): a value appended to has one,
    /// and a key never does. The cell says so, and not these bytes.
    pub head: bool,
}

impl Spill {
    /// How many bytes one is stored in.
    pub const BYTES: usize = 8 + PageNumber::BYTES + 16;

    /// Whether it could be one: some bytes, and not in the page the file's header is in.
    pub(crate) fn is_one(&self) -> bool {
        self.len > 0 && self.page.get() > 0
    }

    pub(crate) fn write(&self, into: &mut [u8]) {
        into[..8].copy_from_slice(&self.len.to_le_bytes());
        into[8..14].copy_from_slice(&self.page.to_bytes());
        into[14..30].copy_from_slice(&self.hash);
    }

    pub(crate) fn read(from: &[u8; Spill::BYTES]) -> Spill {
        let (mut len, mut page, mut hash) = ([0; 8], [0; PageNumber::BYTES], [0; 16]);
        len.copy_from_slice(&from[..8]);
        page.copy_from_slice(&from[8..14]);
        hash.copy_from_slice(&from[14..]);
        Spill { len: u64::from_le_bytes(len), page: PageNumber::from_bytes(page), hash, head: false }
    }
}

/// A key or a value as a cell has it: some bytes here, and the rest elsewhere if there is more.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Part<'p> {
    /// The bytes that are in the cell. Of a key, they are its first after the leaf's prefix.
    pub here: &'p [u8],
    /// Where the rest is. Of a value, `here` is then empty: a value is in the cell or it is not.
    pub rest: Option<Spill>,
}

impl<'p> Part<'p> {
    /// Bytes that are all in the cell.
    #[must_use]
    pub fn whole(here: &'p [u8]) -> Part<'p> {
        Part { here, rest: None }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.here.len() + if self.rest.is_some() { Spill::BYTES } else { 0 }
    }
}

/// One key and what is under it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell<'p> {
    /// The key, after the leaf's prefix.
    pub key: Part<'p>,
    /// The value.
    pub value: Part<'p>,
}

impl Cell<'_> {
    /// How many bytes of a page it takes, its slot included.
    #[must_use]
    pub fn bytes(&self) -> usize {
        2 + CELL + self.key.bytes() + self.value.bytes()
    }
}

/// How long a prefix may be and how much of a key and of a value a cell may hold, in a page of some size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// The most bytes of a prefix. What a leaf's keys share past that stays in its cells.
    pub prefix: usize,
    /// The most bytes of a key, the leaf's prefix not counted. A longer key goes on elsewhere.
    pub key: usize,
    /// The most bytes of a value. A longer one is elsewhere, all of it.
    pub value: usize,
}

impl Limits {
    /// For a page of `page` bytes: an eighth of it for a prefix, an eighth for a key and a quarter for a value,
    /// so that a prefix and two cells of the most there can be, and their spills, fit one page.
    #[must_use]
    pub const fn of(page: usize) -> Limits {
        Limits { prefix: page / 8, key: page / 8, value: page / 4 }
    }

    /// Whether `key` is as a cell or a branch's entry may hold one: no more of it here than may be, and going on
    /// elsewhere only from all that may be here.
    pub(crate) fn takes_key(&self, key: &Part<'_>) -> bool {
        match key.rest {
            Some(rest) => key.here.len() == self.key && rest.is_one() && !rest.head,
            None => key.here.len() <= self.key,
        }
    }

    /// Whether `cell` is one a leaf may hold, and written the one way it can be.
    fn takes(&self, cell: &Cell<'_>) -> bool {
        let key = self.takes_key(&cell.key);
        let value = match cell.value.rest {
            Some(rest) => cell.value.here.is_empty() && rest.len > self.value as u64 && rest.is_one(),
            None => cell.value.here.len() <= self.value,
        };
        key && value
    }
}

/// Why a cell was not put into a leaf.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// The page has no room for it.
    Full,
    /// It is not a cell a leaf may hold: more of a key or of a value than a cell may have, a key that goes on
    /// elsewhere from a cell that is not full of it or with a head, a value elsewhere that a cell could hold, or a
    /// spill of no bytes or in the file's first page.
    NotACell,
    /// The prefix is longer than a prefix may be.
    PrefixTooLong,
    /// A change made where the leaf lies would leave a prefix other than the one the writer gives its cells: the
    /// leaf is to be laid again by the writer.
    PrefixChanges,
}

/// A leaf being written into a page.
pub struct Writer<'p> {
    page: &'p mut [u8],
    stamp: Seq,
    prefix: usize,
    cells: usize,
    /// Where the lowest cell begins.
    low: usize,
}

impl<'p> Writer<'p> {
    /// Begin a leaf in `page`, every key of which begins with `prefix`.
    ///
    /// # Errors
    ///
    /// [`Refused::PrefixTooLong`] if the prefix is more than [`Limits`] allows, and [`Refused::Full`] if the page
    /// cannot hold the prefix and one slot, or is longer than a page can be.
    pub fn new(page: &'p mut [u8], stamp: Seq, prefix: &[u8]) -> Result<Writer<'p>, Refused> {
        let len = page.len();
        if prefix.len() > Limits::of(len).prefix {
            return Err(Refused::PrefixTooLong);
        }
        if len > 1 << 16 || PREFIX + prefix.len() + 2 > len {
            return Err(Refused::Full);
        }
        page.fill(0);
        page[16..18].copy_from_slice(&(prefix.len() as u16).to_le_bytes());
        page[PREFIX..PREFIX + prefix.len()].copy_from_slice(prefix);
        Ok(Writer { page, stamp, prefix: prefix.len(), cells: 0, low: len })
    }

    /// How many bytes are left for cells and their slots.
    #[must_use]
    pub fn room(&self) -> usize {
        self.low - (PREFIX + self.prefix + 2 * self.cells)
    }

    /// Put `cell` after every cell put so far. Its key is to be greater than theirs: that is the caller's to see
    /// to.
    ///
    /// # Errors
    ///
    /// [`Refused::NotACell`] if it is not one a leaf of this page may hold, and [`Refused::Full`] if there is no
    /// room. The leaf is then as it was.
    pub fn push(&mut self, cell: &Cell<'_>) -> Result<(), Refused> {
        if !Limits::of(self.page.len()).takes(cell) {
            return Err(Refused::NotACell);
        }
        if cell.bytes() > self.room() || self.cells == usize::from(u16::MAX) {
            return Err(Refused::Full);
        }
        let begins = self.low - (cell.bytes() - 2);
        lay(self.page, begins, cell);
        let slot = PREFIX + self.prefix + 2 * self.cells;
        self.page[slot..slot + 2].copy_from_slice(&(begins as u16).to_le_bytes());
        (self.low, self.cells) = (begins, self.cells + 1);
        Ok(())
    }

    /// Give the page its header and its checksum. It is then a leaf, whole.
    pub fn finish(self) -> u32 {
        self.finish_by(crate::hash::crc32c)
    }

    /// [`Writer::finish`], with CRC32C taken by `sum`: a function that gives what [`crate::hash::crc32c`] gives,
    /// on every input.
    pub fn finish_by(self, sum: impl Fn(u32, &[u8]) -> u32) -> u32 {
        let header = page::Header { kind: Kind::Leaf, entries: self.cells as u16, stamp: self.stamp };
        header.write(self.page).expect("a page that held a leaf's prefix holds a header");
        page::seal_by(self.page, sum).expect("and so can be sealed")
    }
}

/// Write `cell`'s bytes into `page` from `at`: its flags, its lengths, and its parts.
fn lay(page: &mut [u8], mut at: usize, cell: &Cell<'_>) {
    let flags = if cell.key.rest.is_some() { KEY_SPILLS } else { 0 }
        | match cell.value.rest {
            Some(Spill { head: true, .. }) => VALUE_SPILLS | VALUE_HAS_HEAD,
            Some(_) => VALUE_SPILLS,
            None => 0,
        };
    page[at] = flags;
    page[at + 1..at + 3].copy_from_slice(&(cell.key.here.len() as u16).to_le_bytes());
    page[at + 3..at + 5].copy_from_slice(&(cell.value.here.len() as u16).to_le_bytes());
    at += CELL;
    for part in [&cell.key, &cell.value] {
        page[at..at + part.here.len()].copy_from_slice(part.here);
        at += part.here.len();
        if let Some(rest) = &part.rest {
            rest.write(&mut page[at..at + Spill::BYTES]);
            at += Spill::BYTES;
        }
    }
}

/// The prefix the writer is given for a leaf whose first key and last, after a prefix of `prefix` bytes, have
/// these parts here: the longest the two share, up to what a prefix may be; of one key, all of it up to that; and
/// of none, nothing. The first [`Limits::prefix`] bytes of any key lie in its leaf, its prefix and what its cell has
/// here, so this is the prefix of the whole keys.
fn prefix_of(prefix: usize, ends: Option<(&[u8], &[u8])>, limits: Limits) -> usize {
    ends.map_or(0, |(first, last)| {
        let shared = first.iter().zip(last).take_while(|(one, other)| one == other).count();
        (prefix + shared).min(limits.prefix)
    })
}

/// What a cell that lies whole in its leaf has: its key's part after the leaf's prefix, and its value.
pub type Here<'p> = (&'p [u8], &'p [u8]);

/// A leaf, read from a page.
#[derive(Clone, Copy, Debug)]
pub struct Leaf<'p> {
    page: &'p [u8],
    header: page::Header,
    prefix: usize,
}

impl<'p> Leaf<'p> {
    /// The leaf `page` says it is: its header, its prefix and its slots, each held to the page. The page's
    /// checksum is not looked at, and no cell is until it is asked for.
    ///
    /// # Errors
    ///
    /// What [`page::Header::read`] refuses; [`Malformed::NotA`] for a page of another kind;
    /// [`Malformed::OverLimit`] for a prefix longer than one may be; [`Malformed::OutOfPage`] for a prefix or
    /// slots that do not lie within the page.
    pub fn open(page: &'p [u8]) -> Result<Leaf<'p>, Malformed> {
        let header = page::Header::read(page)?;
        if header.kind != Kind::Leaf {
            return Err(Malformed::NotA(Kind::Leaf));
        }
        if page.len() < PREFIX || page.len() > 1 << 16 {
            return Err(Malformed::OutOfPage);
        }
        let leaf = Leaf { page, header, prefix: usize::from(u16_at(page, 16)) };
        if leaf.prefix > Limits::of(page.len()).prefix {
            return Err(Malformed::OverLimit);
        }
        if leaf.slots_end() > page.len() {
            return Err(Malformed::OutOfPage);
        }
        Ok(leaf)
    }

    /// The leaf `page` is, if all of it is to be believed: its checksum is its bytes', and every cell is one.
    /// This reads the whole page.
    ///
    /// # Errors
    ///
    /// What [`page::check`], [`Leaf::open`] and [`Leaf::cell`] refuse; and [`Malformed::Reserved`] for cells that
    /// are not laid as the writer lays them: the first against the end of the page, each of the rest against the
    /// one before, and zeros between the slots and the last. So no two overlap and none is said twice.
    pub fn whole(page: &'p [u8]) -> Result<Leaf<'p>, Malformed> {
        page::check(page)?;
        let leaf = Leaf::open(page)?;
        leaf.lies()?;
        Ok(leaf)
    }

    /// Whether its cells lie as the writer lays them: the first against the end of the page, each of the rest
    /// against the one before it, and nothing but zeros between the slots and the last. So no two lie over each
    /// other, none is said twice, and a page has one way to be written. Gives where the last begins.
    fn lies(&self) -> Result<usize, Malformed> {
        let mut above = self.page.len();
        for nth in 0..self.len() {
            let begins = usize::from(u16_at(self.page, PREFIX + self.prefix + 2 * nth));
            if begins + self.cell(nth)?.bytes() - 2 != above {
                return Err(Malformed::Reserved);
            }
            above = begins;
        }
        if self.page[self.slots_end()..above].iter().any(|byte| *byte != 0) {
            return Err(Malformed::Reserved);
        }
        Ok(above)
    }

    /// Whether it is laid as the writer lays it, so that a change made where it lies ([`Changing`]) leaves the
    /// bytes the writer lays for the cells it then has: every cell one, lying as [`Leaf::whole`] holds them to, and
    /// its prefix the one the writer is given for its keys, the longest its first and its last share up to what a
    /// prefix may be. The checksum is not looked at. One look at each cell's lengths, and at the bytes between the
    /// slots and the cells.
    #[must_use]
    pub fn laid(&self) -> bool {
        let ends = match (self.cell(0), self.len().checked_sub(1).map(|last| self.cell(last))) {
            (Ok(first), Some(Ok(last))) => Some((first.key.here, last.key.here)),
            (Err(_), None) => None,
            _ => return false,
        };
        self.lies().is_ok() && prefix_of(self.prefix, ends, Limits::of(self.page.len())) == self.prefix
    }

    /// [`Leaf::laid`], giving `each` every cell as it is looked at, in order, so that what a caller wants of the
    /// cells of a leaf it will hold laid costs it no walk of its own (W19). Where the answer is no, `each` has been
    /// given the cells before the one that told it, or all of them: what it gathered is of a leaf not laid.
    pub fn laid_with(&self, mut each: impl FnMut(usize, &Cell<'p>)) -> bool {
        let mut above = self.page.len();
        let mut ends: Option<(&[u8], &[u8])> = None;
        for nth in 0..self.len() {
            let begins = usize::from(u16_at(self.page, PREFIX + self.prefix + 2 * nth));
            let Ok(cell) = self.cell(nth) else { return false };
            if begins + cell.bytes() - 2 != above {
                return false;
            }
            above = begins;
            ends = Some((ends.map_or(cell.key.here, |(first, _)| first), cell.key.here));
            each(nth, &cell);
        }
        self.page[self.slots_end()..above].iter().all(|byte| *byte == 0)
            && prefix_of(self.prefix, ends, Limits::of(self.page.len())) == self.prefix
    }

    /// How many bytes lie between its slots and its lowest cell, of a leaf whose cells lie as [`Leaf::whole`] holds
    /// them to: what a cell and its slot may take. One look at each cell's lengths.
    ///
    /// # Errors
    ///
    /// What [`Leaf::whole`] refuses of where its cells lie.
    pub fn room(&self) -> Result<usize, Malformed> {
        Ok(self.lies()? - self.slots_end())
    }

    /// Where the lowest cell begins, of a leaf whose cells lie as [`Leaf::whole`] holds them to: the last cell's
    /// slot says it, each cell lying against the one before it, and the end of the page if it has none. No cell
    /// is looked at. It is the caller's to know that the cells lie so: of any other leaf it is a number and no more.
    #[must_use]
    pub fn low(&self) -> usize {
        match self.len() {
            0 => self.page.len(),
            cells => usize::from(u16_at(self.page, PREFIX + self.prefix + 2 * (cells - 1))),
        }
    }

    /// [`Leaf::room`] of a leaf the caller holds laid ([`Leaf::laid`]), with no look at a cell (W15).
    #[must_use]
    pub fn room_held(&self) -> usize {
        debug_assert_eq!(self.room(), Ok(self.low() - self.slots_end()), "a leaf held laid lies as the writer lays it");
        self.low() - self.slots_end()
    }

    fn slots_end(&self) -> usize {
        PREFIX + self.prefix + 2 * usize::from(self.header.entries)
    }

    /// The page's header.
    #[must_use]
    pub fn header(&self) -> page::Header {
        self.header
    }

    /// How many cells it has.
    #[must_use]
    pub fn len(&self) -> usize {
        usize::from(self.header.entries)
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// What every key of the leaf begins with.
    #[must_use]
    pub fn prefix(&self) -> &'p [u8] {
        &self.page[PREFIX..PREFIX + self.prefix]
    }

    /// Every cell, in the order of the slots, each held to the page as it is come to.
    pub fn cells(&self) -> impl Iterator<Item = Result<Cell<'p>, Malformed>> + '_ {
        (0..self.len()).map(|nth| self.cell(nth))
    }

    /// How many of the page's first bytes hold its header, its prefix and its slots: all that is read of a leaf
    /// before a cell of it is.
    #[must_use]
    pub fn head(&self) -> usize {
        self.slots_end()
    }

    /// Where in the page the cell with `nth` cells before it begins, as its slot says.
    ///
    /// # Errors
    ///
    /// [`Malformed::OutOfPage`] if the leaf has no such cell, or the slot points into the slots or to where the
    /// five bytes a cell begins with do not lie within the page.
    pub fn begins(&self, nth: usize) -> Result<usize, Malformed> {
        if nth >= self.len() {
            return Err(Malformed::OutOfPage);
        }
        let begins = usize::from(u16_at(self.page, PREFIX + self.prefix + 2 * nth));
        if begins < self.slots_end() || begins + CELL > self.page.len() {
            return Err(Malformed::OutOfPage);
        }
        Ok(begins)
    }

    /// How many bytes the cell that begins at `begins` takes up to the end of its key, and up to its own end, as
    /// the five bytes it begins with say: [`Leaf::key`] reads no byte of the page past the first of the two but
    /// the header, the prefix and the slots, and [`Leaf::cell`] none past the second. Neither is held to the page
    /// here, nor to what a cell may be: those two hold them.
    ///
    /// # Errors
    ///
    /// [`Malformed::OutOfPage`] if the five bytes do not lie within the page.
    pub fn extent(&self, begins: usize) -> Result<(usize, usize), Malformed> {
        let head = self.page.get(begins..begins + CELL).ok_or(Malformed::OutOfPage)?;
        let spill = |flag: u8| if head[0] & flag == 0 { 0 } else { Spill::BYTES };
        let key = CELL + usize::from(u16_at(head, 1)) + spill(KEY_SPILLS);
        Ok((key, key + usize::from(u16_at(head, 3)) + spill(VALUE_SPILLS)))
    }

    /// What the cell with `nth` cells before it has of its key and its value, where it has all of both: the two
    /// as [`Leaf::cell`] gives them for a cell neither of whose parts goes on elsewhere, and none for one that
    /// goes on, which is then read by [`Leaf::cell`]. A walk reads one a row, and most rows lie whole: this puts
    /// no cell together, two parts and where each goes on, to say that neither does (R17).
    ///
    /// # Errors
    ///
    /// What [`Leaf::cell`] refuses for the cell's place, for the five bytes it begins with and, of a cell that
    /// lies whole, for its key and its value. A cell that says it goes on elsewhere is held no further here.
    #[allow(
        clippy::inline_always,
        reason = "a walk reads one a row: called, what it answers goes through memory, a third of a row's time (R17)"
    )]
    #[inline(always)]
    pub fn cell_here(&self, nth: usize) -> Result<Option<Here<'p>>, Malformed> {
        let page = self.page;
        if nth >= self.len() {
            return Err(Malformed::OutOfPage);
        }
        let begins = usize::from(u16_at(page, PREFIX + self.prefix + 2 * nth));
        if begins < self.slots_end() {
            return Err(Malformed::OutOfPage);
        }
        let head = page.get(begins..begins + CELL).ok_or(Malformed::OutOfPage)?;
        let flags = head[0];
        if flags & !(KEY_SPILLS | VALUE_SPILLS | VALUE_HAS_HEAD) != 0
            || (flags & VALUE_HAS_HEAD != 0 && flags & VALUE_SPILLS == 0)
        {
            return Err(Malformed::Reserved);
        }
        let (key_here, value_here) = (usize::from(u16_at(head, 1)), usize::from(u16_at(head, 3)));
        let limits = Limits::of(page.len());
        if key_here > limits.key || value_here > limits.value {
            return Err(Malformed::OverLimit);
        }
        if flags & (KEY_SPILLS | VALUE_SPILLS) != 0 {
            return Ok(None);
        }
        let key = begins + CELL;
        let value = key + key_here;
        let here = page.get(key..value).ok_or(Malformed::OutOfPage)?;
        Ok(Some((here, page.get(value..value + value_here).ok_or(Malformed::OutOfPage)?)))
    }

    /// The key of the cell with `nth` cells before it, as [`Leaf::cell`] gives it, with nothing of the cell read
    /// past its key: what a search looks at ([`Leaf::extent`]).
    ///
    /// # Errors
    ///
    /// What [`Leaf::cell`] refuses for the cell's place, for the five bytes it begins with and for its key.
    pub fn key(&self, nth: usize) -> Result<Part<'p>, Malformed> {
        let (_, _, key, _) = self.through_key(nth)?;
        if Limits::of(self.page.len()).takes_key(&key) { Ok(key) } else { Err(Malformed::Reserved) }
    }

    /// A cell up to the end of its key, which [`Leaf::key`] and [`Leaf::cell`] both read: its flags, how many
    /// bytes of its value it says are here, its key, and where in the page what follows its key begins. The slot
    /// and the five bytes the cell begins with are held to the page and to what a cell may say; the key is not yet
    /// held to what a key may be.
    #[allow(
        clippy::inline_always,
        reason = "a walk reads one a row: called, a cell goes through memory, which is half a row's time (R14)"
    )]
    #[inline(always)]
    fn through_key(&self, nth: usize) -> Result<(u8, usize, Part<'p>, usize), Malformed> {
        let page = self.page;
        if nth >= self.len() {
            return Err(Malformed::OutOfPage);
        }
        let begins = usize::from(u16_at(page, PREFIX + self.prefix + 2 * nth));
        if begins < self.slots_end() {
            return Err(Malformed::OutOfPage);
        }
        let head = page.get(begins..begins + CELL).ok_or(Malformed::OutOfPage)?;
        let flags = head[0];
        if flags & !(KEY_SPILLS | VALUE_SPILLS | VALUE_HAS_HEAD) != 0
            || (flags & VALUE_HAS_HEAD != 0 && flags & VALUE_SPILLS == 0)
        {
            return Err(Malformed::Reserved);
        }
        let (key_here, value_here) = (usize::from(u16_at(head, 1)), usize::from(u16_at(head, 3)));
        let limits = Limits::of(page.len());
        if key_here > limits.key || value_here > limits.value {
            return Err(Malformed::OverLimit);
        }
        let mut at = begins + CELL;
        let bytes = page.get(at..at + key_here).ok_or(Malformed::OutOfPage)?;
        at += key_here;
        let rest = if flags & KEY_SPILLS == 0 {
            None
        } else {
            let spill = page.get(at..at + Spill::BYTES).and_then(|spill| spill.first_chunk());
            at += Spill::BYTES;
            Some(Spill::read(spill.ok_or(Malformed::OutOfPage)?))
        };
        Ok((flags, value_here, Part { here: bytes, rest }, at))
    }

    /// The cell with `nth` cells before it, held to the page.
    ///
    /// # Errors
    ///
    /// [`Malformed::OutOfPage`] if the leaf has no such cell, or the cell does not lie within the page after the
    /// slots; [`Malformed::OverLimit`] if it holds more of a key or of a value than a cell may;
    /// [`Malformed::Reserved`] if it says what no cell says: a flag there is not, a key that goes on from a cell
    /// not full of it, a value elsewhere that is also here or that a cell could hold, a spill of no bytes or in
    /// the file's first page, a head for a value that is not elsewhere.
    #[allow(
        clippy::inline_always,
        reason = "a walk reads one a row: called, a cell goes through memory, which is half a row's time (R14)"
    )]
    #[inline(always)]
    pub fn cell(&self, nth: usize) -> Result<Cell<'p>, Malformed> {
        let page = self.page;
        let (flags, value_here, key, mut at) = self.through_key(nth)?;
        let here = page.get(at..at + value_here).ok_or(Malformed::OutOfPage)?;
        at += value_here;
        let rest = if flags & VALUE_SPILLS == 0 {
            None
        } else {
            let spill = page.get(at..at + Spill::BYTES).and_then(|spill| spill.first_chunk());
            let spill = Spill::read(spill.ok_or(Malformed::OutOfPage)?);
            Some(Spill { head: flags & VALUE_HAS_HEAD != 0, ..spill })
        };
        let cell = Cell { key, value: Part { here, rest } };
        if Limits::of(page.len()).takes(&cell) { Ok(cell) } else { Err(Malformed::Reserved) }
    }
}

/// A leaf laid as the writer lays it ([`Leaf::laid`]), changed where it lies so that it stays so: after each
/// change its bytes are those [`Writer`] lays for the cells it then has, under the same prefix, but for its header's
/// stamp and checksum, which [`Changing::finish`] writes. A change asks nothing of any cell but those it moves.
pub struct Changing<'p> {
    page: &'p mut [u8],
    prefix: usize,
    cells: usize,
    /// Where the lowest cell begins.
    low: usize,
    /// How many bytes of the cells and slots it had its changes have moved.
    moved: usize,
}

impl<'p> Changing<'p> {
    /// `page`, to be changed where it lies, if it is a leaf laid as the writer lays it; or none.
    #[must_use]
    pub fn new(page: &'p mut [u8]) -> Option<Changing<'p>> {
        let leaf = Leaf::open(page).ok()?;
        if !leaf.laid() {
            return None;
        }
        let (prefix, cells) = (leaf.prefix, leaf.len());
        let low = leaf.lies().ok()?;
        Some(Changing { page, prefix, cells, low, moved: 0 })
    }

    /// `page`, to be changed where it lies, which the caller holds to be a leaf laid as the writer lays it: one
    /// [`Leaf::laid`] answered for, changed since by nothing but a `Changing`, which leaves it laid. No cell is
    /// looked at (W15), where [`Changing::new`] walks every one of them twice; a build with checks walks them still
    /// and stops at a page that is not laid. None if it is no leaf.
    #[must_use]
    pub fn held(page: &'p mut [u8]) -> Option<Changing<'p>> {
        let leaf = Leaf::open(page).ok()?;
        debug_assert!(leaf.laid(), "a leaf held laid is laid as the writer lays it");
        let (prefix, cells, low) = (leaf.prefix, leaf.len(), leaf.low());
        Some(Changing { page, prefix, cells, low, moved: 0 })
    }

    /// The leaf it is now. Its header's count is kept as cells are put and taken out.
    #[must_use]
    pub fn leaf(&self) -> Leaf<'_> {
        Leaf::open(self.page).expect("it was a leaf and is kept one")
    }

    /// How many cells it has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cells
    }

    /// Whether it has none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells == 0
    }

    /// How many bytes are left for cells and their slots.
    #[must_use]
    pub fn room(&self) -> usize {
        self.low - (PREFIX + self.prefix + 2 * self.cells)
    }

    /// How many bytes of the cells and slots it had its changes have moved: a put the cells after its place and the
    /// slots from it, a put over the cells after it and the slots after it, a delete the same. What a cell is put is
    /// written, not moved, and is not among them.
    #[must_use]
    pub fn moved(&self) -> usize {
        self.moved
    }

    fn slot(&self, nth: usize) -> usize {
        PREFIX + self.prefix + 2 * nth
    }

    fn begins(&self, nth: usize) -> usize {
        usize::from(u16_at(self.page, self.slot(nth)))
    }

    /// Where the cell before the `nth` begins, which is where the `nth` ends: the end of the page for the first.
    fn above(&self, nth: usize) -> usize {
        if nth == 0 { self.page.len() } else { self.begins(nth - 1) }
    }

    fn set_slot(&mut self, nth: usize, begins: usize) {
        let at = self.slot(nth);
        self.page[at..at + 2].copy_from_slice(&(begins as u16).to_le_bytes());
    }

    fn set_count(&mut self) {
        self.page[2..4].copy_from_slice(&(self.cells as u16).to_le_bytes());
    }

    /// What the cell `nth` has of its key here, or `key` for the one at `at` if it is that one.
    fn key_at<'k>(&'k self, nth: usize, at: usize, key: &'k [u8]) -> &'k [u8] {
        if nth == at { key } else { self.leaf_cell(nth).key.here }
    }

    fn leaf_cell(&self, nth: usize) -> Cell<'_> {
        self.leaf().cell(nth).expect("its cells are cells")
    }

    /// Whether the cells it would have, the `nth` first and last given by these keys, keep its prefix.
    fn keeps_the_prefix(&self, ends: Option<(&[u8], &[u8])>) -> bool {
        prefix_of(self.prefix, ends, Limits::of(self.page.len())) == self.prefix
    }

    /// Put `cell` where the `nth` is, before the cells from there on: its key is to lie between theirs and those
    /// before, and to begin with the leaf's prefix, which its part here comes after. That is the caller's to see to.
    /// The cells after it move down by its length, and their slots after its own.
    ///
    /// # Errors
    ///
    /// [`Refused::NotACell`] if it is not one a leaf of this page may hold, [`Refused::PrefixChanges`] if the leaf
    /// would then have another prefix, and [`Refused::Full`] if there is no room. The leaf is then as it was.
    pub fn put(&mut self, nth: usize, cell: &Cell<'_>) -> Result<(), Refused> {
        assert!(nth <= self.cells, "a place in the leaf or just after it");
        if !Limits::of(self.page.len()).takes(cell) {
            return Err(Refused::NotACell);
        }
        let first = if nth == 0 { cell.key.here } else { self.leaf_cell(0).key.here };
        let last = if nth == self.cells { cell.key.here } else { self.leaf_cell(self.cells - 1).key.here };
        if !self.keeps_the_prefix(Some((first, last))) {
            return Err(Refused::PrefixChanges);
        }
        if cell.bytes() > self.room() || self.cells == usize::from(u16::MAX) {
            return Err(Refused::Full);
        }
        let (len, above) = (cell.bytes() - 2, self.above(nth));
        self.moved += (above - self.low) + 2 * (self.cells - nth);
        self.page.copy_within(self.low..above, self.low - len);
        lay(self.page, above - len, cell);
        self.page.copy_within(self.slot(nth)..self.slot(self.cells), self.slot(nth) + 2);
        self.cells += 1;
        self.set_slot(nth, above - len);
        for after in nth + 1..self.cells {
            let begins = self.begins(after) - len;
            self.set_slot(after, begins);
        }
        self.low -= len;
        self.set_count();
        Ok(())
    }

    /// Put `cell` over the `nth`, whose key it is to have. The cells after it move by the difference of the two.
    ///
    /// # Errors
    ///
    /// As [`Changing::put`].
    pub fn put_over(&mut self, nth: usize, cell: &Cell<'_>) -> Result<(), Refused> {
        assert!(nth < self.cells, "a cell of the leaf");
        if !Limits::of(self.page.len()).takes(cell) {
            return Err(Refused::NotACell);
        }
        let last = self.cells - 1;
        let ends = (self.key_at(0, nth, cell.key.here), self.key_at(last, nth, cell.key.here));
        if !self.keeps_the_prefix(Some(ends)) {
            return Err(Refused::PrefixChanges);
        }
        let (was, len, above) = (self.leaf_cell(nth).bytes() - 2, cell.bytes() - 2, self.above(nth));
        if len > was && len - was > self.room() {
            return Err(Refused::Full);
        }
        // The cells after it, from the lowest to where it begins, move by the difference.
        let (from, to) = (self.low, above - was);
        self.moved += (to - from) + 2 * (self.cells - nth - 1);
        let low = self.low + was - len;
        self.page.copy_within(from..to, low);
        if low > from {
            self.page[from..low].fill(0);
        }
        lay(self.page, above - len, cell);
        self.set_slot(nth, above - len);
        for after in nth + 1..self.cells {
            let begins = self.begins(after) + was - len;
            self.set_slot(after, begins);
        }
        self.low = low;
        Ok(())
    }

    /// Take the `nth` out. The cells after it move up by its length, its slot is taken out, and what they leave is
    /// written to zeros.
    ///
    /// # Errors
    ///
    /// [`Refused::PrefixChanges`] if the leaf would then have another prefix. It is then as it was.
    pub fn delete(&mut self, nth: usize) -> Result<(), Refused> {
        assert!(nth < self.cells, "a cell of the leaf");
        let ends = match self.cells {
            1 => None,
            _ => {
                let first = self.leaf_cell(usize::from(nth == 0)).key.here;
                let last = self.leaf_cell(self.cells - 1 - usize::from(nth == self.cells - 1)).key.here;
                Some((first, last))
            }
        };
        if !self.keeps_the_prefix(ends) {
            return Err(Refused::PrefixChanges);
        }
        let (len, above) = (self.leaf_cell(nth).bytes() - 2, self.above(nth));
        let begins = above - len;
        self.moved += (begins - self.low) + 2 * (self.cells - nth - 1);
        self.page.copy_within(self.low..begins, self.low + len);
        self.page[self.low..self.low + len].fill(0);
        self.page.copy_within(self.slot(nth + 1)..self.slot(self.cells), self.slot(nth));
        self.cells -= 1;
        let end = self.slot(self.cells);
        self.page[end..end + 2].fill(0);
        for after in nth..self.cells {
            let begins = self.begins(after) + len;
            self.set_slot(after, begins);
        }
        self.low += len;
        self.set_count();
        Ok(())
    }

    /// Say where the `nth` cell's value lies: `rest`, over what the cell has for it now, which is to be a value that
    /// lies elsewhere. The cell is of one length whatever a spill says, so nothing else of the leaf changes; and its
    /// flag for a head is `rest`'s.
    ///
    /// # Errors
    ///
    /// [`Refused::NotACell`] if the cell's value does not lie elsewhere, or `rest` is not one a cell may hold for it.
    /// The leaf is then as it was.
    pub fn place_value(&mut self, nth: usize, rest: Spill) -> Result<(), Refused> {
        assert!(nth < self.cells, "a cell of the leaf");
        let cell = self.leaf_cell(nth);
        let limits = Limits::of(self.page.len());
        if !limits.takes(&Cell { key: cell.key, value: Part { here: &[], rest: Some(rest) } })
            || cell.value.rest.is_none()
        {
            return Err(Refused::NotACell);
        }
        let (begins, len) = (self.begins(nth), cell.bytes() - 2);
        let at = begins + len - Spill::BYTES;
        rest.write(&mut self.page[at..at + Spill::BYTES]);
        if rest.head {
            self.page[begins] |= VALUE_HAS_HEAD;
        } else {
            self.page[begins] &= !VALUE_HAS_HEAD;
        }
        Ok(())
    }

    /// Say where the rest of the `nth` cell's key lies: `rest`, over what the cell has for it now, which is to be a key
    /// that goes on elsewhere. The spill lies right after the bytes of the key the cell holds, and is of one length
    /// whatever it says, so nothing else of the leaf changes.
    ///
    /// # Errors
    ///
    /// [`Refused::NotACell`] if the cell's key does not go on elsewhere, or `rest` is not one a cell may hold for it: a
    /// key's rest has no head, and is not in the file's first page. The leaf is then as it was.
    pub fn place_key(&mut self, nth: usize, rest: Spill) -> Result<(), Refused> {
        assert!(nth < self.cells, "a cell of the leaf");
        let cell = self.leaf_cell(nth);
        let limits = Limits::of(self.page.len());
        let here = cell.key.here.len();
        if cell.key.rest.is_none()
            || !limits.takes(&Cell { key: Part { here: cell.key.here, rest: Some(rest) }, ..cell })
        {
            return Err(Refused::NotACell);
        }
        let at = self.begins(nth) + CELL + here;
        rest.write(&mut self.page[at..at + Spill::BYTES]);
        Ok(())
    }

    /// Give the page its header, under `stamp`, and its checksum taken by `sum`, as [`Writer::finish_by`] does.
    pub fn finish_by(self, stamp: Seq, sum: impl Fn(u32, &[u8]) -> u32) -> u32 {
        let header = page::Header { kind: Kind::Leaf, entries: self.cells as u16, stamp };
        header.write(self.page).expect("a leaf holds a header");
        page::seal_by(self.page, sum).expect("and so can be sealed")
    }

    /// [`Changing::finish_by`], by the format's sum.
    pub fn finish(self, stamp: Seq) -> u32 {
        self.finish_by(stamp, crate::hash::crc32c)
    }
}

#[cfg(test)]
mod tests {
    use super::{Cell, Leaf, Limits, Part, Refused, Spill, Writer};
    use crate::page::{self, Kind};
    use crate::seq::Seq;
    use crate::{Malformed, PageNumber};

    const ELSEWHERE: Spill = Spill {
        len: 0x0102_0304_0506,
        page: PageNumber::new(0x0A0B_0C0D_0E0F).expect("it is within 48 bits"),
        hash: [0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF],
        head: false,
    };

    /// A page of 109 bytes, which no file has, so that all of it can be read here. A cell of it holds at most
    /// thirteen bytes of a key and twenty-seven of a value.
    const PAGE: usize = 109;

    /// A leaf of two cells whose keys begin `k:`. The first is `k:a` over `1`; the second is a key that begins
    /// `k:bcdefghijklmn` and goes on elsewhere, over a value that is elsewhere.
    #[rustfmt::skip]
    const GOLDEN: [u8; PAGE] = [
        1, 0, 2, 0,                         // a leaf of two cells
        0x00, 0x00, 0x00, 0x00,             // its checksum, filled in below
        5, 0, 0, 0, 1, 0, 0, 0,             // written by place 5 of epoch 1
        2, 0, b'k', b':',                   // a prefix of two bytes
        102, 0, 24, 0,                      // the cells begin at 102 and at 24
        // nothing between: the cells have filled the page
        // at 24, the second cell: both parts elsewhere, thirteen bytes of the key here and none of the value
        3, 13, 0, 0, 0,
        b'b', b'c', b'd', b'e', b'f', b'g', b'h', b'i', b'j', b'k', b'l', b'm', b'n',
        0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00, 0x00, // the rest of the key: so many bytes,
        0x0F, 0x0E, 0x0D, 0x0C, 0x0B, 0x0A,             // from this page on,
        0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, // that hash to this
        0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF,
        0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00, 0x00, // and the value, the same way
        0x0F, 0x0E, 0x0D, 0x0C, 0x0B, 0x0A,
        0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF,
        // at 102, the first cell: one byte of key and one of value, all of each
        0, 1, 0, 1, 0, b'a', b'1',
    ];

    /// The checksum of that page.
    const SUM: u32 = 0xCB3E_45B8;

    fn golden() -> [u8; PAGE] {
        let mut page = GOLDEN;
        page[4..8].copy_from_slice(&SUM.to_le_bytes());
        page
    }

    fn cells() -> [Cell<'static>; 2] {
        let first = Cell { key: Part::whole(b"a"), value: Part::whole(b"1") };
        let rest = Some(ELSEWHERE);
        [first, Cell { key: Part { here: b"bcdefghijklmn", rest }, value: Part { here: b"", rest } }]
    }

    /// A page is whole only as the writer lays it: the first cell against the end of the page, each of the
    /// rest against the one before, zeros between the slots and the last. A page that reads cell by cell and
    /// is laid any other way has a sound checksum and is not whole.
    #[test]
    fn a_leaf_laid_as_no_writer_lays_one_is_not_whole() {
        let mut page = [0xEE; 4096];
        let mut writer = Writer::new(&mut page, Seq::new(1, 5), b"k:").expect("it has room");
        for (key, value) in [(&b"a"[..], &b"one"[..]), (b"b", b"two"), (b"c", b"three")] {
            writer.push(&Cell { key: Part::whole(key), value: Part::whole(value) }).expect("it has room");
        }
        writer.finish();
        assert!(Leaf::whole(&page).is_ok());
        let slot = |nth: usize| super::PREFIX + 2 + 2 * nth;
        let laid = |change: &dyn Fn(&mut [u8; 4096])| {
            let mut page = page;
            change(&mut page);
            page::seal(&mut page).expect("it is a page");
            let cells = Leaf::open(&page).expect("it opens").cells().filter(|cell| cell.is_ok()).count();
            (cells, Leaf::whole(&page).err())
        };
        // Two slots that say one cell: every cell reads, and one is there twice.
        let twice = laid(&|page| page.copy_within(slot(0)..slot(0) + 2, slot(1)));
        assert_eq!(twice, (3, Some(Malformed::Reserved)));
        // The cells in another order than their slots: each reads, and none lies against the one before.
        let swapped = laid(&|page| {
            let (first, second) = ([page[slot(0)], page[slot(0) + 1]], [page[slot(1)], page[slot(1) + 1]]);
            page[slot(0)..slot(0) + 2].copy_from_slice(&second);
            page[slot(1)..slot(1) + 2].copy_from_slice(&first);
        });
        assert_eq!(swapped, (3, Some(Malformed::Reserved)));
        // A byte that is not zero where nothing is.
        assert_eq!(laid(&|page| page[2000] = 1), (3, Some(Malformed::Reserved)));
        // And changed back, it is whole.
        assert_eq!(laid(&|_| {}), (3, None));
    }

    #[test]
    fn the_bytes_of_a_leaf() {
        let mut page = [0xEE; PAGE];
        let mut writer = Writer::new(&mut page, Seq::new(1, 5), b"k:").expect("it has room");
        assert_eq!(writer.room(), PAGE - 20);
        for cell in cells() {
            writer.push(&cell).expect("it has room");
        }
        assert_eq!(writer.room(), 0);
        assert_eq!(writer.finish(), SUM);
        assert_eq!(page, golden());
        for leaf in [Leaf::open(&page), Leaf::whole(&page)] {
            let leaf = leaf.expect("it is a leaf");
            assert_eq!(leaf.header(), page::Header { kind: Kind::Leaf, entries: 2, stamp: Seq::new(1, 5) });
            assert_eq!((leaf.len(), leaf.is_empty(), leaf.prefix()), (2, false, &b"k:"[..]));
            assert!(leaf.cells().eq(cells().map(Ok)));
            assert_eq!(leaf.cell(2), Err(Malformed::OutOfPage));
        }
    }

    #[test]
    fn a_leaf_of_nothing_is_a_leaf() {
        let mut page = [0xEE; 64];
        Writer::new(&mut page, Seq::NONE, b"").expect("it has room").finish();
        let leaf = Leaf::whole(&page).expect("it is a leaf");
        assert!(leaf.is_empty() && leaf.prefix().is_empty() && leaf.cells().next().is_none());
    }

    /// A prefix and two cells of the most a cell may be, with a spill each, at every size a page is.
    #[test]
    fn a_prefix_and_two_cells_of_the_most_there_can_be_fit_a_page() {
        let long = [7u8; 1 << 14];
        let mut room = [0u8; 1 << 16];
        for size in [4096, 8192, 16384, 32768, 65536] {
            let page = &mut room[..size];
            let limits = Limits::of(size);
            let mut writer = Writer::new(page, Seq::NONE, &long[..limits.prefix]).expect("it has room");
            let key = Part { here: &long[..limits.key], rest: Some(ELSEWHERE) };
            for _ in 0..2 {
                writer.push(&Cell { key, value: Part::whole(&long[..limits.value]) }).expect("two fit");
            }
            writer.finish();
            assert_eq!(Leaf::whole(page).map(|leaf| leaf.len()), Ok(2), "{size}");
        }
        assert_eq!(Writer::new(&mut [0; PAGE], Seq::NONE, &long[..14]).err(), Some(Refused::PrefixTooLong));
    }

    #[test]
    fn what_is_no_cell_is_refused_and_so_is_one_there_is_no_room_for() {
        let mut page = [0; PAGE];
        let mut writer = Writer::new(&mut page, Seq::NONE, b"").expect("it has room");
        let limits = Limits::of(PAGE);
        assert_eq!((limits.prefix, limits.key, limits.value), (13, 13, 27));
        let long = [7u8; 28];
        let rest = Some(ELSEWHERE);
        let small = Some(Spill { len: 27, ..ELSEWHERE });
        let of_nothing = Some(Spill { len: 0, ..ELSEWHERE });
        let in_the_header = Some(Spill { page: PageNumber::new(0).expect("it is"), ..ELSEWHERE });
        let headed = Some(Spill { head: true, ..ELSEWHERE });
        let key = Part::whole(b"k");
        let no_cells = [
            ("more of a key than a cell may hold", Cell { key: Part::whole(&long[..14]), value: Part::whole(b"") }),
            ("more of a value", Cell { key, value: Part::whole(&long) }),
            ("a value here and elsewhere", Cell { key, value: Part { here: b"v", rest } }),
            ("a value elsewhere that a cell could hold", Cell { key, value: Part { here: b"", rest: small } }),
            ("a key that goes on from a cell not full of it", Cell { key: Part { here: b"k", rest }, value: key }),
            ("a spill of nothing", Cell { key, value: Part { here: b"", rest: of_nothing } }),
            ("a spill in the file's first page", Cell { key, value: Part { here: b"", rest: in_the_header } }),
            ("a key with a head", Cell { key: Part { here: &long[..13], rest: headed }, value: key }),
        ];
        for (what, no_cell) in no_cells {
            assert_eq!(writer.push(&no_cell), Err(Refused::NotACell), "{what}");
        }
        // The most a cell may be goes in once, and a second time there is no room: the leaf is as it was.
        let most = Cell { key: Part { here: &long[..13], rest }, value: Part { here: b"", rest } };
        let room = writer.room();
        writer.push(&most).expect("it has room");
        assert_eq!(writer.push(&most), Err(Refused::Full));
        assert_eq!(writer.room(), room - most.bytes());
        writer.finish();
        assert_eq!(Leaf::whole(&page).expect("it is a leaf").len(), 1);
        assert_eq!(Writer::new(&mut [0; 19], Seq::NONE, b"").err(), Some(Refused::Full));
    }

    /// A value with a head is a value elsewhere whose cell says so in its third bit, and the bit is read back. It says
    /// nothing of a value that is not elsewhere.
    #[test]
    fn a_value_with_a_head_is_told_by_the_third_bit_of_its_cell() {
        let mut page = [0; PAGE];
        let mut writer = Writer::new(&mut page, Seq::NONE, b"").expect("it has room");
        let headed = Spill { head: true, ..ELSEWHERE };
        let cell = Cell { key: Part::whole(b"k"), value: Part { here: b"", rest: Some(headed) } };
        writer.push(&cell).expect("it has room");
        writer.finish();
        let begins = PAGE - (cell.bytes() - 2);
        assert_eq!(page[begins], 0b110);
        assert_eq!(Leaf::whole(&page).and_then(|leaf| leaf.cell(0)), Ok(cell));
        // Without it, the same bytes are the value as it lies.
        let mut plain = page;
        plain[begins] = 0b010;
        let plain = sealed(plain);
        assert_eq!(Leaf::whole(&plain).and_then(|leaf| leaf.cell(0)).map(|cell| cell.value.rest), Ok(Some(ELSEWHERE)));
        // A head for a key, or for a value that is here, is no cell.
        for flags in [0b100, 0b101] {
            let mut odd = page;
            odd[begins] = flags;
            assert!(Leaf::open(&sealed(odd)).and_then(|leaf| leaf.cell(0)).is_err(), "{flags:#b}");
        }
    }

    /// With its checksum made right again, so that what is wrong with it is what it is refused for.
    fn sealed(mut page: [u8; PAGE]) -> [u8; PAGE] {
        page::seal(&mut page).expect("it is long enough");
        page
    }

    #[test]
    fn what_is_not_a_leaf_is_refused_for_what_it_is() {
        let with = |at: usize, byte: u8| {
            let mut page = golden();
            page[at] = byte;
            sealed(page)
        };
        assert_eq!(Leaf::open(&with(0, 2)).err(), Some(Malformed::NotA(Kind::Leaf)));
        assert_eq!(Leaf::open(&with(16, 14)).err(), Some(Malformed::OverLimit));
        assert_eq!(Leaf::open(&with(2, 60)).err(), Some(Malformed::OutOfPage));
        // A leaf opens whatever its cells are, and each cell is refused for what it is when it is asked for.
        let refused = [
            ("a slot that points into the slots", 20, 21, 0, Malformed::OutOfPage),
            ("a slot that points past the page", 20, PAGE as u8, 0, Malformed::OutOfPage),
            ("a cell that runs off the end", 105, 9, 0, Malformed::OutOfPage),
            ("more of a key than a cell may hold", 25, 14, 1, Malformed::OverLimit),
            ("more of a value", 105, 28, 0, Malformed::OverLimit),
            ("a flag there is not", 102, 4, 0, Malformed::Reserved),
            ("a value elsewhere and here", 27, 1, 1, Malformed::Reserved),
            ("a key that goes on from a cell not full of it", 25, 12, 1, Malformed::Reserved),
            ("a spill of nothing", 42, 0, 1, Malformed::Reserved),
        ];
        for (what, at, byte, nth, why) in refused {
            let mut page = with(at, byte);
            if what == "a spill of nothing" {
                page[42..50].fill(0);
                page = sealed(page);
            }
            let leaf = Leaf::open(&page).expect("its header, prefix and slots are a leaf's");
            assert_eq!(leaf.cell(nth), Err(why), "{what}");
            assert_eq!(Leaf::whole(&page).err(), Some(why), "{what}");
        }
        // Only the whole pass looks at the checksum.
        let mut torn = golden();
        torn[108] ^= 1;
        assert!(Leaf::open(&torn).is_ok());
        assert!(matches!(Leaf::whole(&torn), Err(Malformed::Checksum { .. })));
        assert_eq!(Leaf::open(&golden()[..15]).err(), Some(Malformed::TooShort { needs: 16, has: 15 }));
    }

    /// Every byte of the leaf made every value it can be: whatever the page then says, opening it and asking for
    /// each cell gives cells that lie within the page and are ones a writer would write, or reasons, and never
    /// looks outside the page.
    #[test]
    fn no_byte_of_a_leaf_makes_reading_it_look_outside_the_page() {
        let (mut cells, mut refused) = (0, 0);
        for at in 0..PAGE {
            for byte in 0..=255u8 {
                let mut page = golden();
                page[at] = byte;
                let Ok(leaf) = Leaf::open(&page) else {
                    refused += 1;
                    continue;
                };
                for cell in leaf.cells() {
                    match cell {
                        Ok(cell) => {
                            cells += 1;
                            assert!(Limits::of(PAGE).takes(&cell));
                        }
                        Err(_) => refused += 1,
                    }
                }
            }
        }
        assert!(cells > 10_000 && refused > 1000, "{cells} cells and {refused} refused");
    }

    /// Every byte of the leaf made every value it can be, and each cell asked for whole and as what it has here
    /// ([`Leaf::cell_here`]). A cell that is one and lies whole in the leaf is its key's part and its value, the
    /// same bytes; one whose key or value goes on elsewhere is none; one that is refused is refused for the same
    /// reason, or is none where it says it goes on elsewhere, and is then refused when it is read whole.
    #[test]
    fn a_cell_that_lies_whole_is_read_as_its_cell_is() {
        let (mut here, mut elsewhere, mut refused, mut refused_whole) = (0, 0, 0, 0);
        for at in 0..PAGE {
            for byte in 0..=255u8 {
                let mut page = golden();
                page[at] = byte;
                let Ok(leaf) = Leaf::open(&page) else { continue };
                assert_eq!(leaf.cell_here(leaf.len()), Err(Malformed::OutOfPage));
                for nth in 0..leaf.len() {
                    match (leaf.cell(nth), leaf.cell_here(nth)) {
                        (Ok(cell), Ok(Some((key, value)))) => {
                            assert_eq!(
                                (cell.key.rest, cell.value.rest),
                                (None, None),
                                "byte {at} as {byte}, cell {nth}"
                            );
                            assert_eq!(
                                (cell.key.here, cell.value.here),
                                (key, value),
                                "byte {at} as {byte}, cell {nth}"
                            );
                            // The same bytes, where they lie, and not bytes that are equal.
                            let lie = (cell.key.here.as_ptr(), cell.value.here.as_ptr());
                            assert_eq!(lie, (key.as_ptr(), value.as_ptr()), "byte {at} as {byte}, cell {nth}");
                            here += 1;
                        }
                        (Ok(cell), Ok(None)) => {
                            let goes_on = cell.key.rest.is_some() || cell.value.rest.is_some();
                            assert!(goes_on, "byte {at} as {byte}, cell {nth}");
                            elsewhere += 1;
                        }
                        (Err(why), Err(here)) => {
                            assert_eq!(why, here, "byte {at} as {byte}, cell {nth}");
                            refused += 1;
                        }
                        // Refused whole for what lies past the five bytes it begins with: those were held here.
                        (Err(why), Ok(None)) => {
                            assert_ne!(why, Malformed::OverLimit, "byte {at} as {byte}, cell {nth}");
                            refused_whole += 1;
                        }
                        (cell, here) => {
                            panic!("byte {at} as {byte}, cell {nth}: {cell:?} whole, {here:?} of what it has here")
                        }
                    }
                }
            }
        }
        let counted = [here, elsewhere, refused, refused_whole];
        assert!(here > 10_000 && elsewhere > 10_000 && refused > 100 && refused_whole > 10, "{counted:?}");
    }

    /// Every byte of the leaf made every value it can be, and each cell asked for three ways. Its key alone
    /// ([`Leaf::key`]) is the key its cell has wherever the cell is one, and is refused for no reason its cell is
    /// not refused for. And a cell is read from the bytes its extent says and no others: of a page that has the
    /// leaf's head and the cell's bytes and is filled with something else everywhere else, the cell is the same
    /// cell, and of one that has the head and the cell's bytes up to its key's end, the key is the same key; and
    /// with the last of those bytes changed, neither is.
    #[test]
    fn a_cell_and_its_key_are_read_from_the_bytes_their_extent_says() {
        let (mut cells, mut keys_alone, mut refused) = (0, 0, 0);
        for at in 0..PAGE {
            for byte in 0..=255u8 {
                let mut page = golden();
                page[at] = byte;
                let Ok(leaf) = Leaf::open(&page) else { continue };
                assert!(leaf.head() <= PAGE);
                assert_eq!(leaf.begins(leaf.len()), Err(Malformed::OutOfPage));
                assert_eq!(leaf.key(leaf.len()), Err(Malformed::OutOfPage));
                for nth in 0..leaf.len() {
                    let (cell, key) = (leaf.cell(nth), leaf.key(nth));
                    match (&cell, &key) {
                        (Ok(cell), key) => assert_eq!(key, &Ok(cell.key), "byte {at} as {byte}, cell {nth}"),
                        (Err(why), Err(of_the_key)) => assert_eq!(why, of_the_key, "byte {at} as {byte}, cell {nth}"),
                        (Err(_), Ok(key)) => {
                            assert!(Limits::of(PAGE).takes_key(key), "byte {at} as {byte}, cell {nth}");
                            keys_alone += 1;
                        }
                    }
                    let Ok(begins) = leaf.begins(nth) else {
                        assert_eq!((cell, key.err()), (Err(Malformed::OutOfPage), Some(Malformed::OutOfPage)));
                        refused += 1;
                        continue;
                    };
                    assert!(begins >= leaf.head() && begins + super::CELL <= PAGE);
                    let (to_key, to_end) = leaf.extent(begins).expect("the five bytes lie within the page");
                    assert!(super::CELL <= to_key && to_key <= to_end);
                    for (to, whole) in [(to_key, false), (to_end, true)] {
                        let mut parts = [0x5a ^ byte; PAGE];
                        parts[..leaf.head()].copy_from_slice(&page[..leaf.head()]);
                        let end = (begins + to).min(PAGE);
                        parts[begins..end].copy_from_slice(&page[begins..end]);
                        let of_parts = Leaf::open(&parts).expect("its head is the leaf's");
                        if whole {
                            assert_eq!(of_parts.cell(nth), cell, "byte {at} as {byte}, cell {nth}");
                            cells += usize::from(cell.is_ok());
                        } else {
                            assert_eq!(of_parts.key(nth), key, "byte {at} as {byte}, cell {nth}");
                        }
                        // And of no fewer: without the last of them, what was read is not read.
                        parts[end - 1] ^= 0xff;
                        let of_fewer = Leaf::open(&parts).expect("its head is the leaf's");
                        if whole && cell.is_ok() && to > super::CELL {
                            assert_ne!(of_fewer.cell(nth), cell, "byte {at} as {byte}, cell {nth}");
                        }
                        if !whole && key.is_ok() && to > super::CELL {
                            assert_ne!(of_fewer.key(nth), key, "byte {at} as {byte}, cell {nth}");
                        }
                    }
                }
            }
        }
        assert!(
            cells > 10_000 && keys_alone > 10 && refused > 100,
            "{cells} cells, {keys_alone} keys, {refused} refused"
        );
    }
}
