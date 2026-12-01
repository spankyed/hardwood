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
//! | 0 | bit 0: the key goes on elsewhere. Bit 1: the value is elsewhere. The rest zero |
//! | 1..3 | how many bytes of the key are here |
//! | 3..5 | how many bytes of the value are here: none, if it is elsewhere |
//! | then | those bytes of the key; a [`Spill`] for the rest of it, if it goes on; and those bytes of the value, or a [`Spill`] for all of it |
//!
//! **Nothing is too long.** A key of any length is a key: what of it does not fit here lies in pages of its own,
//! as a big value does, and the cell says where and what those bytes hash to. So that two cells always fit a page,
//! a cell keeps at most an eighth of a page of a key and a quarter of a page of a value ([`Limits`]).
//!
//! Reading one believes nothing: every length and every place is held to the page before it is used, so no bytes
//! make it panic or look outside the page. What it does not say is that the keys are in order or that a spill's
//! pages hold what its hash says, which need more than this page to know.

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

/// Bytes that lie in pages of their own: all of a big value, or what of a long key a cell does not hold.
///
/// They are `len` bytes in whole pages one after another from `page`, the last page filled out with zeros.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spill {
    /// How many bytes there are.
    pub len: u64,
    /// The first page they lie in.
    pub page: PageNumber,
    /// What they hash to.
    pub hash: Hash128,
}

impl Spill {
    /// How many bytes one is stored in.
    pub const BYTES: usize = 8 + PageNumber::BYTES + 16;

    fn write(&self, into: &mut [u8]) {
        into[..8].copy_from_slice(&self.len.to_le_bytes());
        into[8..14].copy_from_slice(&self.page.to_bytes());
        into[14..30].copy_from_slice(&self.hash);
    }

    fn read(from: &[u8; Spill::BYTES]) -> Spill {
        let (mut len, mut page, mut hash) = ([0; 8], [0; PageNumber::BYTES], [0; 16]);
        len.copy_from_slice(&from[..8]);
        page.copy_from_slice(&from[8..14]);
        hash.copy_from_slice(&from[14..]);
        Spill { len: u64::from_le_bytes(len), page: PageNumber::from_bytes(page), hash }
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

    fn bytes(&self) -> usize {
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

/// How much of a key and of a value a cell may hold, in a page of some size.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// The most bytes of a key, the leaf's prefix not counted. A longer key goes on elsewhere.
    pub key: usize,
    /// The most bytes of a value. A longer one is elsewhere, all of it.
    pub value: usize,
}

impl Limits {
    /// For a page of `page` bytes: an eighth of it for a key and a quarter for a value, so that two cells of the
    /// most there can be, and their spills, fit one page.
    #[must_use]
    pub const fn of(page: usize) -> Limits {
        Limits { key: page / 8, value: page / 4 }
    }
}

/// Why a cell was not put into a leaf.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// The page has no room for it.
    Full,
    /// It holds more of a key or of a value than a cell may, or a value both here and elsewhere.
    NotACell,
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
    /// [`Refused::Full`] if the page cannot hold the prefix and one slot, or is longer than a page can be.
    pub fn new(page: &'p mut [u8], stamp: Seq, prefix: &[u8]) -> Result<Writer<'p>, Refused> {
        let len = page.len();
        if len > 1 << 16 || PREFIX + prefix.len() + 2 > len || prefix.len() > usize::from(u16::MAX) {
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
        let limits = Limits::of(self.page.len());
        let value_is_both = cell.value.rest.is_some() && !cell.value.here.is_empty();
        if cell.key.here.len() > limits.key || cell.value.here.len() > limits.value || value_is_both {
            return Err(Refused::NotACell);
        }
        if cell.bytes() > self.room() || self.cells == usize::from(u16::MAX) {
            return Err(Refused::Full);
        }
        let begins = self.low - (cell.bytes() - 2);
        let mut at = begins;
        let flags = if cell.key.rest.is_some() { KEY_SPILLS } else { 0 }
            | if cell.value.rest.is_some() { VALUE_SPILLS } else { 0 };
        self.page[at] = flags;
        self.page[at + 1..at + 3].copy_from_slice(&(cell.key.here.len() as u16).to_le_bytes());
        self.page[at + 3..at + 5].copy_from_slice(&(cell.value.here.len() as u16).to_le_bytes());
        at += CELL;
        for part in [&cell.key, &cell.value] {
            self.page[at..at + part.here.len()].copy_from_slice(part.here);
            at += part.here.len();
            if let Some(rest) = &part.rest {
                rest.write(&mut self.page[at..at + Spill::BYTES]);
                at += Spill::BYTES;
            }
        }
        let slot = PREFIX + self.prefix + 2 * self.cells;
        self.page[slot..slot + 2].copy_from_slice(&(begins as u16).to_le_bytes());
        (self.low, self.cells) = (begins, self.cells + 1);
        Ok(())
    }

    /// Give the page its header and its checksum. It is then a leaf, whole.
    pub fn finish(self) -> u32 {
        let header = page::Header { kind: Kind::Leaf, entries: self.cells as u16, stamp: self.stamp };
        header.write(self.page).expect("a page that held a leaf's prefix holds a header");
        page::seal(self.page).expect("and so can be sealed")
    }
}

/// A leaf, read from a page.
#[derive(Clone, Copy, Debug)]
pub struct Leaf<'p> {
    page: &'p [u8],
    header: page::Header,
    prefix: usize,
}

impl<'p> Leaf<'p> {
    /// The leaf `page` is, if it is one and is whole: its checksum is its bytes', and every cell lies within it.
    ///
    /// # Errors
    ///
    /// What [`page::check`] refuses; [`Malformed::NotA`] for a page of another kind; [`Malformed::OutOfPage`] for
    /// a prefix, a slot or a cell that does not lie within the page; [`Malformed::Reserved`] for a cell that says
    /// what no cell says.
    pub fn read(page: &'p [u8]) -> Result<Leaf<'p>, Malformed> {
        let header = page::check(page)?;
        if header.kind != Kind::Leaf {
            return Err(Malformed::NotA(Kind::Leaf));
        }
        if page.len() < PREFIX || page.len() > 1 << 16 {
            return Err(Malformed::OutOfPage);
        }
        let leaf = Leaf { page, header, prefix: usize::from(u16_at(page, 16)) };
        if leaf.slots_end() > page.len() {
            return Err(Malformed::OutOfPage);
        }
        for nth in 0..leaf.len() {
            leaf.cell_at(nth)?;
        }
        Ok(leaf)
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

    /// The cell with `nth` cells before it, or `None` if there are not so many.
    #[must_use]
    pub fn cell(&self, nth: usize) -> Option<Cell<'p>> {
        // Every cell was held to the page when the leaf was read.
        (nth < self.len()).then(|| self.cell_at(nth).ok()).flatten()
    }

    /// Every cell, in the order of the slots.
    pub fn cells(&self) -> impl Iterator<Item = Cell<'p>> + '_ {
        (0..self.len()).filter_map(|nth| self.cell(nth))
    }

    fn cell_at(&self, nth: usize) -> Result<Cell<'p>, Malformed> {
        let page = self.page;
        let begins = usize::from(u16_at(page, PREFIX + self.prefix + 2 * nth));
        if begins < self.slots_end() {
            return Err(Malformed::OutOfPage);
        }
        let head = page.get(begins..begins + CELL).ok_or(Malformed::OutOfPage)?;
        let flags = head[0];
        if flags & !(KEY_SPILLS | VALUE_SPILLS) != 0 {
            return Err(Malformed::Reserved);
        }
        let (key_here, value_here) = (usize::from(u16_at(head, 1)), usize::from(u16_at(head, 3)));
        if flags & VALUE_SPILLS != 0 && value_here != 0 {
            return Err(Malformed::Reserved);
        }
        let mut at = begins + CELL;
        let mut part = |here: usize, spills: bool| -> Result<Part<'p>, Malformed> {
            let bytes = page.get(at..at + here).ok_or(Malformed::OutOfPage)?;
            at += here;
            let rest = if spills {
                let spill = page.get(at..at + Spill::BYTES).and_then(|spill| spill.first_chunk());
                at += Spill::BYTES;
                Some(Spill::read(spill.ok_or(Malformed::OutOfPage)?))
            } else {
                None
            };
            Ok(Part { here: bytes, rest })
        };
        let key = part(key_here, flags & KEY_SPILLS != 0)?;
        let value = part(value_here, flags & VALUE_SPILLS != 0)?;
        Ok(Cell { key, value })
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
    };

    /// A leaf of two cells whose keys begin `k:`. The first is `k:a` over `1`; the second is a key that begins
    /// `k:bc` and goes on elsewhere, over a value that is elsewhere. A page of 98 bytes, which no file has, so
    /// that all of it can be read here.
    #[rustfmt::skip]
    const GOLDEN: [u8; 98] = [
        1, 0, 2, 0,                         // a leaf of two cells
        0x00, 0x00, 0x00, 0x00,             // its checksum, filled in below
        5, 0, 0, 0, 1, 0, 0, 0,             // written by place 5 of epoch 1
        2, 0, b'k', b':',                   // a prefix of two bytes
        91, 0, 24, 0,                       // the cells begin at 91 and at 24
        // nothing between: the cells have filled the page
        // at 24, the second cell: both parts elsewhere, two bytes of the key here and none of the value
        3, 2, 0, 0, 0, b'b', b'c',
        0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00, 0x00, // the rest of the key: so many bytes,
        0x0F, 0x0E, 0x0D, 0x0C, 0x0B, 0x0A,             // from this page on,
        0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, // that hash to this
        0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF,
        0x06, 0x05, 0x04, 0x03, 0x02, 0x01, 0x00, 0x00, // and the value, the same way
        0x0F, 0x0E, 0x0D, 0x0C, 0x0B, 0x0A,
        0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7,
        0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF,
        // at 91, the first cell: one byte of key and one of value, all of each
        0, 1, 0, 1, 0, b'a', b'1',
    ];

    /// The checksum of that page.
    const SUM: u32 = 0xCD3C_48F4;

    fn golden() -> [u8; 98] {
        let mut page = GOLDEN;
        page[4..8].copy_from_slice(&SUM.to_le_bytes());
        page
    }

    fn cells() -> [Cell<'static>; 2] {
        let first = Cell { key: Part::whole(b"a"), value: Part::whole(b"1") };
        let rest = Some(ELSEWHERE);
        [first, Cell { key: Part { here: b"bc", rest }, value: Part { here: b"", rest } }]
    }

    #[test]
    fn the_bytes_of_a_leaf() {
        let mut page = [0xEE; 98];
        let mut writer = Writer::new(&mut page, Seq::new(1, 5), b"k:").expect("it has room");
        assert_eq!(writer.room(), 98 - 20);
        for cell in cells() {
            writer.push(&cell).expect("it has room");
        }
        assert_eq!(writer.room(), 0);
        assert_eq!(writer.finish(), SUM);
        assert_eq!(page, golden());
        let leaf = Leaf::read(&page).expect("it is a leaf");
        assert_eq!(leaf.header(), page::Header { kind: Kind::Leaf, entries: 2, stamp: Seq::new(1, 5) });
        assert_eq!((leaf.len(), leaf.is_empty(), leaf.prefix()), (2, false, &b"k:"[..]));
        assert!(leaf.cells().eq(cells()));
        assert_eq!(leaf.cell(2), None);
    }

    #[test]
    fn a_leaf_of_nothing_is_a_leaf() {
        let mut page = [0xEE; 64];
        Writer::new(&mut page, Seq::NONE, b"").expect("it has room").finish();
        let leaf = Leaf::read(&page).expect("it is a leaf");
        assert!(leaf.is_empty() && leaf.prefix().is_empty() && leaf.cells().next().is_none());
    }

    #[test]
    fn a_cell_that_does_not_fit_or_is_no_cell_is_refused_and_the_leaf_is_as_it_was() {
        let mut page = [0; 96];
        let mut writer = Writer::new(&mut page, Seq::NONE, b"").expect("it has room");
        let limits = Limits::of(96);
        assert_eq!((limits.key, limits.value), (12, 24));
        let long = [7u8; 25];
        let too_much_key = Cell { key: Part::whole(&long[..13]), value: Part::whole(b"") };
        let too_much_value = Cell { key: Part::whole(b"k"), value: Part::whole(&long) };
        let both = Cell { key: Part::whole(b"k"), value: Part { here: b"v", rest: Some(ELSEWHERE) } };
        for no_cell in [too_much_key, too_much_value, both] {
            assert_eq!(writer.push(&no_cell), Err(Refused::NotACell));
        }
        // The most a cell may hold goes in twice, with both spills, and a third time there is no room.
        let rest = Some(ELSEWHERE);
        let most = Cell { key: Part { here: &long[..2], rest }, value: Part { here: b"", rest } };
        let room = writer.room();
        writer.push(&most).expect("it has room");
        assert_eq!(writer.room(), room - most.bytes());
        let one = Cell { key: Part::whole(&long[..12]), value: Part::whole(&long[..24]) };
        assert_eq!(writer.push(&one), Err(Refused::Full));
        assert_eq!(writer.room(), room - most.bytes());
        writer.finish();
        assert_eq!(Leaf::read(&page).expect("it is a leaf").len(), 1);
        assert_eq!(Writer::new(&mut [0; 19], Seq::NONE, b"").err(), Some(Refused::Full));
        assert_eq!(Writer::new(&mut [0; 24], Seq::NONE, b"prefix").err(), Some(Refused::Full));
    }

    /// With its checksum made right again, so that what is wrong with it is what it is refused for.
    fn sealed(mut page: [u8; 98]) -> [u8; 98] {
        page::seal(&mut page).expect("it is long enough");
        page
    }

    #[test]
    fn what_is_not_a_leaf_is_refused_for_what_it_is() {
        let mut branch = golden();
        branch[0] = 2;
        assert_eq!(Leaf::read(&sealed(branch)).err(), Some(Malformed::NotA(Kind::Leaf)));
        let mut prefix = golden();
        prefix[16] = 90;
        assert_eq!(Leaf::read(&sealed(prefix)).err(), Some(Malformed::OutOfPage));
        let mut cells = golden();
        cells[2] = 60;
        assert_eq!(Leaf::read(&sealed(cells)).err(), Some(Malformed::OutOfPage));
        // A slot that points into the slots, one that points past the page, and a cell that runs off the end.
        for (at, byte) in [(20, 21), (20, 98), (92, 9), (94, 9)] {
            let mut page = golden();
            page[at] = byte;
            assert_eq!(Leaf::read(&sealed(page)).err(), Some(Malformed::OutOfPage), "{at}");
        }
        let mut flag = golden();
        flag[91] = 4;
        assert_eq!(Leaf::read(&sealed(flag)).err(), Some(Malformed::Reserved));
        // A value said to be elsewhere and also here.
        let mut both = golden();
        both[27] = 1;
        assert_eq!(Leaf::read(&sealed(both)).err(), Some(Malformed::Reserved));
        let mut torn = golden();
        torn[97] ^= 1;
        assert!(matches!(Leaf::read(&torn), Err(Malformed::Checksum { .. })));
        assert_eq!(Leaf::read(&golden()[..15]).err(), Some(Malformed::TooShort { needs: 16, has: 15 }));
    }

    /// Every byte of the leaf made every value it can be, and the page sealed again so that it is read: whatever
    /// it then says, reading it gives a leaf whose every cell lies within the page, or a reason, and never looks
    /// outside the page.
    #[test]
    fn no_byte_of_a_leaf_makes_reading_it_look_outside_the_page() {
        let (mut leaves, mut refused) = (0, 0);
        for at in 0..98 {
            for byte in 0..=255u8 {
                let mut page = golden();
                page[at] = byte;
                match Leaf::read(&sealed(page)) {
                    Ok(leaf) => {
                        leaves += 1;
                        assert!(leaf.cells().count() == leaf.len() && leaf.prefix().len() <= 98);
                    }
                    Err(_) => refused += 1,
                }
            }
        }
        assert!(leaves > 1000 && refused > 1000, "{leaves} leaves and {refused} refused");
    }
}
