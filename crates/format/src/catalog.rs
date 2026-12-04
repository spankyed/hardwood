//! A catalog entry: what the tree of named trees holds under a tree's name.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..6 | the root's page, or zero for a tree that holds nothing |
//! | 6..10 | the root's checksum |
//! | 10..18 | the root's stamp |
//! | 18..26 | the commit that last made the root a page that commit did not write |
//! | 26..34 | how many keys the tree holds |
//! | 34..50 | the tree's content hash |
//! | 50..58 | the commit that made the tree |
//! | 58 | bit 0: the tree keeps a sum. Bit 1: it keeps a least and a greatest. The rest zero |
//! | 59..61, 61 | where in a value the summed field begins, and how many bytes it is: one to eight |
//! | 62..64, 64 | the same of the field a least and a greatest are kept of: one to sixteen |
//! | 65 | how many levels the tree has: none if it holds nothing, one if its root is a leaf |
//! | 66..72 | the reach: the highest page anything of the tree lies in, as a branch's entry says of a child. No lower than the root's page, and zero if it holds nothing |
//! | 72.. | the summary of the whole tree: sixteen bytes of sum if it keeps one, then sixteen of the least and sixteen of the greatest if it keeps those |
//!
//! It is what a branch's entry is for a child, said of a root, with what only a tree has: when it was made, when
//! its root was last put in place whole, and its layout. The layout says which summaries the tree carries and of
//! which field, and so how wide the summary is in this entry and in every entry of the tree's branches.
//!
//! **A tree that holds nothing has no root.** Its page is zero, which is the file's header and never a tree's,
//! and everything said of a root is zero with it, its height too. A tree with a root holds at least one key. So
//! there is one way to write an empty tree.
//!
//! **The height is what every way down is held to.** A page so many levels below the root is a branch, and the
//! last is a leaf: one compare a level, which catches a page of the wrong kind on the path it is on, where a
//! descent that followed whatever kind it found would go down the wrong number of levels.

use crate::hash::Hash128;
use crate::seq::Seq;
use crate::{Malformed, PageNumber, u16_at, u32_at, u64_at};

/// A field of fixed width at a fixed place in every value of a tree: an unsigned number, its first byte the most
/// significant.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Field {
    /// How many bytes into a value it begins.
    pub at: u16,
    /// How many bytes it is.
    pub width: u8,
}

/// The summaries a tree carries besides its count and its content hash, which every tree has.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Layout {
    /// A field of one to eight bytes whose sum is kept, in 128 bits.
    pub sum: Option<Field>,
    /// A field of one to sixteen bytes whose least and greatest are kept.
    pub least_and_greatest: Option<Field>,
}

impl Layout {
    /// Whether it is one a tree may have: each field it names is of a width that field may be.
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.sum.is_none_or(|field| (1..=8).contains(&field.width))
            && self.least_and_greatest.is_none_or(|field| (1..=16).contains(&field.width))
    }

    /// How many bytes the summary of any part of such a tree is.
    #[must_use]
    pub fn summary(&self) -> usize {
        16 * usize::from(self.sum.is_some()) + 32 * usize::from(self.least_and_greatest.is_some())
    }
}

/// The most bytes a summary is.
pub const SUMMARY: usize = 48;

/// What the catalog holds of one tree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry<'s> {
    /// The root, if the tree holds anything: its page, the checksum that page carries, and its stamp.
    pub root: Option<(PageNumber, u32, Seq)>,
    /// The commit that last made the root a page that commit did not write: a tree swapped in, or a root with
    /// one child left giving way to that child.
    pub swapped: Seq,
    /// How many levels the tree has: none if it has no root, one if its root is a leaf.
    pub height: u8,
    /// The highest page anything of the tree lies in: its pages and the pages of its keys and values that go on
    /// elsewhere. No lower than the root's page, and zero if it has no root.
    pub reach: PageNumber,
    /// How many keys the tree holds.
    pub count: u64,
    /// The tree's content hash.
    pub hash: Hash128,
    /// The commit that made the tree.
    pub created: Seq,
    /// Which summaries it carries.
    pub layout: Layout,
    /// The summary of the whole tree, of the width its layout says.
    pub summary: &'s [u8],
}

const SUMS: u8 = 1 << 0;
const LEAST_AND_GREATEST: u8 = 1 << 1;

impl<'s> Entry<'s> {
    /// How many bytes one is before its summary.
    pub const FIXED: usize = 72;

    /// The most bytes one is.
    pub const MOST: usize = Entry::FIXED + SUMMARY;

    /// How many bytes this one is stored in.
    #[must_use]
    pub fn bytes(&self) -> usize {
        Entry::FIXED + self.layout.summary()
    }

    /// Whether it is one a catalog may hold, and written the one way it can be.
    fn is_one(&self) -> bool {
        let rooted = match self.root {
            Some((page, ..)) => page.get() > 0 && self.count > 0 && self.height > 0 && self.reach >= page,
            None => {
                let nothing = self.count == 0 && self.height == 0 && self.hash == [0; 16] && self.reach.get() == 0;
                nothing && self.summary.iter().all(|byte| *byte == 0)
            }
        };
        rooted && self.layout.is_sound() && self.summary.len() == self.layout.summary()
    }

    /// Write it into `into`, and say how many bytes it took.
    ///
    /// # Errors
    ///
    /// [`Malformed::Reserved`] if it is not an entry a catalog may hold, and [`Malformed::TooShort`] if `into`
    /// has no room for it. Nothing is then written.
    pub fn write(&self, into: &mut [u8]) -> Result<usize, Malformed> {
        if !self.is_one() {
            return Err(Malformed::Reserved);
        }
        let (needs, has) = (self.bytes(), into.len());
        let into = into.get_mut(..needs).ok_or(Malformed::TooShort { needs, has })?;
        into.fill(0);
        if let Some((page, checksum, stamp)) = self.root {
            into[..6].copy_from_slice(&page.to_bytes());
            into[6..10].copy_from_slice(&checksum.to_le_bytes());
            into[10..18].copy_from_slice(&stamp.to_bytes());
        }
        into[18..26].copy_from_slice(&self.swapped.to_bytes());
        into[26..34].copy_from_slice(&self.count.to_le_bytes());
        into[34..50].copy_from_slice(&self.hash);
        into[50..58].copy_from_slice(&self.created.to_bytes());
        for (bit, field, at) in [(SUMS, self.layout.sum, 59), (LEAST_AND_GREATEST, self.layout.least_and_greatest, 62)]
        {
            if let Some(field) = field {
                into[58] |= bit;
                into[at..at + 2].copy_from_slice(&field.at.to_le_bytes());
                into[at + 2] = field.width;
            }
        }
        into[65] = self.height;
        into[66..72].copy_from_slice(&self.reach.to_bytes());
        into[Entry::FIXED..].copy_from_slice(self.summary);
        Ok(needs)
    }

    /// The entry `from` is. It is all of `from`: a catalog's value is one entry and nothing more.
    ///
    /// # Errors
    ///
    /// [`Malformed::TooShort`] for fewer bytes than an entry has before its summary; [`Malformed::Reserved`] for
    /// what no entry says: a flag there is not, a field of a width it may not be or said of a summary the tree
    /// does not keep, a summary not of the width the layout gives, a root with no keys or no height, or keys or
    /// a height or a reach with no root, a reach lower than the root.
    pub fn read(from: &'s [u8]) -> Result<Entry<'s>, Malformed> {
        let (needs, has) = (Entry::FIXED, from.len());
        let fixed = from.get(..needs).ok_or(Malformed::TooShort { needs, has })?;
        let flags = fixed[58];
        if flags & !(SUMS | LEAST_AND_GREATEST) != 0 {
            return Err(Malformed::Reserved);
        }
        let field = |bit: u8, at: usize| -> Result<Option<Field>, Malformed> {
            let field = Field { at: u16_at(fixed, at), width: fixed[at + 2] };
            match flags & bit != 0 {
                true => Ok(Some(field)),
                false if field == (Field { at: 0, width: 0 }) => Ok(None),
                false => Err(Malformed::Reserved),
            }
        };
        let layout = Layout { sum: field(SUMS, 59)?, least_and_greatest: field(LEAST_AND_GREATEST, 62)? };
        let mut page = [0; PageNumber::BYTES];
        page.copy_from_slice(&fixed[..6]);
        let page = PageNumber::from_bytes(page);
        let rooted = (page, u32_at(fixed, 6), Seq::from_bytes(u64_at(fixed, 10).to_le_bytes()));
        if page.get() == 0 && rooted != (page, 0, Seq::NONE) {
            return Err(Malformed::Reserved);
        }
        let mut hash = [0; 16];
        hash.copy_from_slice(&fixed[34..50]);
        let mut reach = [0; PageNumber::BYTES];
        reach.copy_from_slice(&fixed[66..72]);
        let entry = Entry {
            root: (page.get() > 0).then_some(rooted),
            swapped: Seq::from_bytes(u64_at(fixed, 18).to_le_bytes()),
            height: fixed[65],
            reach: PageNumber::from_bytes(reach),
            count: u64_at(fixed, 26),
            hash,
            created: Seq::from_bytes(u64_at(fixed, 50).to_le_bytes()),
            layout,
            summary: &from[Entry::FIXED..],
        };
        if entry.is_one() { Ok(entry) } else { Err(Malformed::Reserved) }
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Field, Layout};
    use crate::seq::Seq;
    use crate::{Malformed, PageNumber};

    const SUMMARY: [u8; 48] = {
        let mut summary = [0; 48];
        let mut at = 0;
        while at < 48 {
            summary[at] = 0xC0 + at as u8;
            at += 1;
        }
        summary
    };

    fn rooted() -> Entry<'static> {
        Entry {
            root: Some((PageNumber::new(0x0A0B_0C0D_0E0F).expect("it is within 48 bits"), 0x1122_3344, Seq::new(2, 9))),
            swapped: Seq::new(2, 3),
            height: 3,
            reach: PageNumber::new(0x0A0B_0C0D_0F00).expect("it is within 48 bits"),
            count: 0x0102_0304_0506_0708,
            hash: [0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF],
            created: Seq::new(1, 1),
            layout: Layout {
                sum: Some(Field { at: 0x0102, width: 8 }),
                least_and_greatest: Some(Field { at: 0x0304, width: 16 }),
            },
            summary: &SUMMARY,
        }
    }

    /// A tree with a root and both summaries, byte for byte, before its forty-eight bytes of summary.
    #[rustfmt::skip]
    const GOLDEN: [u8; 72] = [
        0x0F, 0x0E, 0x0D, 0x0C, 0x0B, 0x0A,             // the root's page
        0x44, 0x33, 0x22, 0x11,                         // its checksum
        9, 0, 0, 0, 2, 0, 0, 0,                         // its stamp: place 9 of epoch 2
        3, 0, 0, 0, 2, 0, 0, 0,                         // the root last put in place whole at place 3 of epoch 2
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // how many keys
        0xB0, 0xB1, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, // the content hash
        0xB8, 0xB9, 0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF,
        1, 0, 0, 0, 1, 0, 0, 0,                         // made at place 1 of epoch 1
        3,                                              // it keeps a sum, and a least and a greatest
        0x02, 0x01, 8,                                  // the sum is of eight bytes at 0x0102
        0x04, 0x03, 16,                                 // the other of sixteen at 0x0304
        3,                                              // three levels
        0x00, 0x0F, 0x0D, 0x0C, 0x0B, 0x0A,             // the highest page anything of it lies in
    ];

    #[test]
    fn the_bytes_of_a_catalog_entry() {
        let entry = rooted();
        let mut bytes = [0xEE; Entry::MOST];
        assert_eq!(entry.write(&mut bytes), Ok(120));
        assert_eq!(bytes[..72], GOLDEN);
        assert_eq!(bytes[72..], SUMMARY);
        assert_eq!(Entry::read(&bytes), Ok(entry));
        assert_eq!(entry.write(&mut bytes[..119]), Err(Malformed::TooShort { needs: 120, has: 119 }));
    }

    #[test]
    fn a_tree_that_holds_nothing_has_no_root_and_is_zero_where_a_root_is_said() {
        let empty = Entry {
            root: None,
            swapped: Seq::NONE,
            height: 0,
            reach: PageNumber::new(0).expect("it is within 48 bits"),
            count: 0,
            hash: [0; 16],
            created: Seq::new(1, 7),
            layout: Layout::default(),
            summary: &[],
        };
        let mut bytes = [0xEE; 72];
        assert_eq!(empty.write(&mut bytes), Ok(72));
        assert!(
            bytes[..50].iter().all(|byte| *byte == 0) && bytes[50] == 7 && bytes[58..].iter().all(|byte| *byte == 0)
        );
        assert_eq!(Entry::read(&bytes), Ok(empty));
        // With a summary kept, of nothing: zeros of its width.
        let layout = Layout { sum: Some(Field { at: 0, width: 4 }), least_and_greatest: None };
        let summed = Entry { layout, summary: &[0; 16], ..empty };
        let mut bytes = [0xEE; 88];
        assert_eq!(summed.write(&mut bytes), Ok(88));
        assert_eq!(Entry::read(&bytes), Ok(summed));
    }

    #[test]
    fn what_is_no_entry_is_not_written() {
        let entry = rooted();
        let zero = PageNumber::new(0).expect("it is within 48 bits");
        let empty = Entry { root: None, height: 0, reach: zero, count: 0, hash: [0; 16], summary: &[0; 48], ..entry };
        let below = PageNumber::new(0x0A0B_0C0D_0E0E).expect("it is within 48 bits");
        let wide = Layout { sum: Some(Field { at: 0, width: 9 }), ..entry.layout };
        let none = Layout { least_and_greatest: Some(Field { at: 0, width: 0 }), ..entry.layout };
        let no_entries = [
            ("a root with no keys", Entry { count: 0, ..entry }),
            ("a root with no height", Entry { height: 0, ..entry }),
            ("a height with no root", Entry { height: 1, ..empty }),
            ("a reach with no root", Entry { reach: below, ..empty }),
            ("a reach lower than the root", Entry { reach: below, ..entry }),
            ("keys with no root", Entry { count: 1, ..empty }),
            ("a hash of something with no root", Entry { hash: [1; 16], ..empty }),
            ("a summary of something with no root", Entry { summary: &SUMMARY, ..empty }),
            ("a summed field of nine bytes", Entry { layout: wide, ..entry }),
            ("a field of no bytes", Entry { layout: none, ..entry }),
            ("a summary of another width", Entry { summary: &SUMMARY[..47], ..entry }),
        ];
        let mut bytes = [0xEE; Entry::MOST];
        for (what, no_entry) in no_entries {
            assert_eq!(no_entry.write(&mut bytes), Err(Malformed::Reserved), "{what}");
            assert!(bytes.iter().all(|byte| *byte == 0xEE), "{what}");
        }
        assert_eq!(empty.write(&mut bytes), Ok(120));
    }

    #[test]
    fn what_is_no_entry_is_refused_when_read() {
        let mut golden = [0; 120];
        rooted().write(&mut golden).expect("it is one");
        let with = |at: usize, byte: u8| {
            let mut bytes = golden;
            bytes[at] = byte;
            bytes
        };
        let refused = [
            ("a flag there is not", 58, 7),
            ("a root with no height", 65, 0),
            ("a summed field of nine bytes", 61, 9),
            ("a field of no bytes", 64, 0),
            ("a field said of a summary the tree does not keep", 58, 1),
            ("a reach lower than the root", 67, 0x0E),
        ];
        for (what, at, byte) in refused {
            assert_eq!(Entry::read(&with(at, byte)), Err(Malformed::Reserved), "{what}");
        }
        assert_eq!(Entry::read(&golden[..119]), Err(Malformed::Reserved), "a summary of another width");
        assert_eq!(Entry::read(&golden[..71]), Err(Malformed::TooShort { needs: 72, has: 71 }));
        // A root's page of zero with a checksum, and with keys, and with a reach.
        let mut unrooted = golden;
        unrooted[..6].fill(0);
        assert_eq!(Entry::read(&unrooted), Err(Malformed::Reserved));
        unrooted[6..18].fill(0);
        assert_eq!(Entry::read(&unrooted), Err(Malformed::Reserved));
        unrooted[26..34].fill(0);
        unrooted[34..50].fill(0);
        unrooted[65] = 0;
        unrooted[72..].fill(0);
        assert_eq!(Entry::read(&unrooted), Err(Malformed::Reserved), "a reach with no root");
        unrooted[66..72].fill(0);
        assert!(Entry::read(&unrooted).is_ok(), "and with none, it is a tree that holds nothing");
    }

    /// Every byte of an entry made every value it can be: what is read is an entry that writes back to the same
    /// bytes, or a reason.
    #[test]
    fn what_is_read_as_an_entry_is_written_as_the_bytes_it_was_read_from() {
        let mut golden = [0; 120];
        rooted().write(&mut golden).expect("it is one");
        let (mut entries, mut refused) = (0, 0);
        for at in 0..120 {
            for byte in 0..=255u8 {
                let mut bytes = golden;
                bytes[at] = byte;
                match Entry::read(&bytes) {
                    Ok(entry) => {
                        let mut again = [0xEE; 120];
                        assert_eq!(entry.write(&mut again), Ok(120));
                        assert_eq!(again, bytes, "{at} {byte}");
                        entries += 1;
                    }
                    Err(_) => refused += 1,
                }
            }
        }
        assert!(entries > 20_000 && refused > 500, "{entries} entries and {refused} refused");
    }
}
