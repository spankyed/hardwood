//! The journal: a segment's header, and the records the segments hold.
//!
//! The journal is the only root (`docs/design.md`, Commit, durability and recovery). A commit, a checkpoint, the
//! start of a session and the move into the next segment are each a record, and records follow each other in a
//! chain: every record carries the chain hash of the one before it, so a record that is whole and follows the
//! record before is part of the history, and one that does not is not, wherever it lies.
//!
//! **A segment's header**, its first bytes:
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..8 | `hwjournl` |
//! | 8..12 | the format version |
//! | 12..16 | zero |
//! | 16..32 | which database this is, as the data file's header says it |
//! | 32..40 | the segment's number |
//! | 40..44 | CRC32C of bytes 0..40 |
//!
//! **A record**, from its first byte:
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..4 | how many bytes the record is, these among them |
//! | 4..8 | CRC32C of the whole record with these four bytes taken as zero |
//! | 8 | its kind |
//! | 9..12 | zero |
//! | 12..16 | the epoch of the session that appended it |
//! | 16..24 | the durable sequence number published when it was appended |
//! | 24..40 | the chain hash of the record before it: BLAKE3 cut to 128 bits of that record's bytes |
//! | 40.. | what its kind carries |
//!
//! What each kind carries after the header:
//!
//! - **part** (1): operations. A record of a transaction that is not its last; it commits nothing alone.
//! - **commit** (2): its sequence number (8), the content hash as of it (16), then operations. A transaction's
//!   last record, and the only one of a small transaction. Its number is of the epoch the record was appended in.
//! - **checkpoint** (3): the sequence number of the commit it is of (8), that commit's content hash (16), whether
//!   there is a catalog (1), the catalog's root as a branch entry has a child (50), how many levels the catalog
//!   has (1), and where what the commit says of the file's space is, as a value in pages of its own is named:
//!   how many bytes (8), the first page (6) and their hash (16). With no catalog the 51 bytes after the flag are
//!   zero, and with no space the last 30.
//! - **epoch** (4): nothing. A session starts; it numbers nothing.
//! - **seal** (5): the number of the segment the journal goes on in (8). Whatever the segment holds after it is
//!   not read.
//!
//! **An operation** is what replay does again, and nothing about pages: a tag (1), then each byte string as its
//! length (4) and its bytes, each bound of a range as a tag (1: 0 none, 1 from or to and with, 2 not with) and
//! its key if it has one, a layout as the catalog's flags (1) and each field's place (2) and width (1), and an
//! epoch's end as the epoch (4) and the place of its last commit (4).
//!
//! | tag | operation | what follows |
//! | --- | --- | --- |
//! | 1 | put | tree, key, value |
//! | 2 | delete | tree, key |
//! | 3 | delete a range | tree, start, end |
//! | 4 | make a tree | tree, layout |
//! | 5 | drop a tree | tree |
//! | 6 | name a tree again | from, to |
//! | 7 | swap two trees | one, other |
//! | 8 | where an epoch ended | epoch, place |
//! | 9 | link a value staged | tree, key, where the value lies as a leaf cell names it (31) |
//! | 10 | append to a value | tree, key, the bytes appended |
//! | 11 | plant a tree built aside | tree, its catalog entry, its extents |
//! | 12 | the transaction maintains | nothing |
//!
//! A tree planted is named by the catalog entry it is to have, as a byte string, with no commit in it: what made it and
//! last swapped it is the commit's own, and both are zero. Its extents are a byte string of each extent's first page (6)
//! and how many pages it is (8), in the order they were filled. Every page of each is a page of the tree.
//!
//! A transaction that maintains says that what it writes changes how something is stored and not what it means: a fold
//! or a merge of an index (`docs/design.md`, Maintenance commits). Replay does nothing for it, and a consumer of the
//! journal may pass the commit over.
//!
//! A record is at most [`Record::MOST`] bytes and never spans segments: a transaction larger than that is a
//! series of part records, the last of which is its commit record. A value too large for one record is staged,
//! which is stage 4's.

use core::ops::Bound;

use crate::branch::Child;
use crate::catalog::{Entry, Field, Layout};
use crate::file::Database;
use crate::hash::{Blake3, Hash128, crc32c};
use crate::leaf::Spill;
use crate::seq::Seq;
use crate::{Malformed, PageNumber, VERSION, first, u16_at, u32_at, u64_at};

/// What a segment begins with.
pub const MAGIC: [u8; 8] = *b"hwjournl";

/// A segment's header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment {
    /// Which database the segment is of.
    pub database: Database,
    /// Its number. Segments are made one at a time, each one more than the last.
    pub number: u64,
}

impl Segment {
    /// How many bytes it is.
    pub const BYTES: usize = 44;

    /// As it is stored.
    #[must_use]
    pub fn to_bytes(self) -> [u8; Segment::BYTES] {
        let mut bytes = [0; Segment::BYTES];
        bytes[..8].copy_from_slice(&MAGIC);
        bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
        bytes[16..32].copy_from_slice(&self.database);
        bytes[32..40].copy_from_slice(&self.number.to_le_bytes());
        let checksum = crc32c(0, &bytes[..40]);
        bytes[40..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    /// The header a segment's first bytes are.
    ///
    /// # Errors
    ///
    /// In this order: too few bytes, not a segment, a checksum that is not the bytes', a version this build does
    /// not have, a byte kept zero that is not.
    pub fn from_bytes(bytes: &[u8]) -> Result<Segment, Malformed> {
        let bytes = first::<{ Segment::BYTES }>(bytes)?;
        if bytes[..8] != MAGIC {
            return Err(Malformed::NotAJournal);
        }
        let (carried, computed) = (u32_at(bytes, 40), crc32c(0, &bytes[..40]));
        if carried != computed {
            return Err(Malformed::Checksum { carried, computed });
        }
        match u32_at(bytes, 8) {
            VERSION if u32_at(bytes, 12) == 0 => {
                let mut database = [0; 16];
                database.copy_from_slice(&bytes[16..32]);
                Ok(Segment { database, number: u64_at(bytes, 32) })
            }
            VERSION => Err(Malformed::Reserved),
            other => Err(Malformed::UnknownVersion(other)),
        }
    }
}

/// What a record is, with what its kind carries besides operations.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// A record of a transaction that is not its last.
    Part,
    /// A transaction's last record: the commit.
    Commit {
        /// Its sequence number, of the epoch the record says it was appended in.
        seq: Seq,
        /// The content hash of every tree as of it.
        content: Hash128,
    },
    /// The data file, synced, holds the tree as of a commit.
    Checkpoint {
        /// The commit's sequence number.
        seq: Seq,
        /// The commit's content hash, which the tree is held to when it is taken.
        content: Hash128,
        /// The catalog's root as a branch entry has a child, and how many levels the catalog has: none if the
        /// commit had no tree.
        root: Option<(Child, u8)>,
        /// Where what the commit says of the file's space is written: none for a commit that wrote none.
        space: Option<Spill>,
        /// The commit of the newest checkpoint as this was appended, which is held before this one: an older one, or
        /// none.
        before: Seq,
    },
    /// An epoch starts.
    Epoch {
        /// The commit of the checkpoint the session stands on: none newer, whose record is before this one, is one. Of
        /// an epoch before the one that starts.
        stands_on: Seq,
        /// The commit of the checkpoint held before that one: an older one, or none.
        before: Seq,
    },
    /// The journal goes on in the segment of this number.
    Seal {
        /// The next segment's number.
        next: u64,
    },
    /// What its header says is durable is: appended by a writer gone idle once every commit was durable and no record
    /// yet said so, after the sync that made them so and not synced by it, so that a reader that writes nothing
    /// takes the commits before it as synced (`docs/track.md`, D2c). It carries nothing but its header.
    Vouch,
}

impl Kind {
    fn tag(&self) -> u8 {
        match self {
            Kind::Part => 1,
            Kind::Commit { .. } => 2,
            Kind::Checkpoint { .. } => 3,
            Kind::Epoch { .. } => 4,
            Kind::Seal { .. } => 5,
            Kind::Vouch => 6,
        }
    }

    /// How many bytes it carries after the record's header and before any operation.
    fn fixed(&self) -> usize {
        match self {
            Kind::Part => 0,
            Kind::Commit { .. } => 24,
            Kind::Checkpoint { .. } => CHECKPOINT,
            Kind::Epoch { .. } => 16,
            Kind::Seal { .. } => 8,
            Kind::Vouch => 0,
        }
    }

    /// Whether operations follow what it carries.
    fn has_ops(&self) -> bool {
        matches!(self, Kind::Part | Kind::Commit { .. })
    }

    fn write(&self, into: &mut [u8]) {
        match *self {
            Kind::Part | Kind::Vouch => {}
            Kind::Commit { seq, content } => {
                into[..8].copy_from_slice(&seq.to_bytes());
                into[8..24].copy_from_slice(&content);
            }
            Kind::Checkpoint { seq, content, root, space, before } => {
                into[..8].copy_from_slice(&seq.to_bytes());
                into[8..24].copy_from_slice(&content);
                if let Some((child, height)) = root {
                    into[24] = 1;
                    child.write(&mut into[25..25 + Child::BYTES]);
                    into[25 + Child::BYTES] = height;
                }
                if let Some(space) = space {
                    space.write(&mut into[SPACE..BEFORE]);
                }
                into[BEFORE..CHECKPOINT].copy_from_slice(&before.to_bytes());
            }
            Kind::Epoch { stands_on, before } => {
                into[..8].copy_from_slice(&stands_on.to_bytes());
                into[8..16].copy_from_slice(&before.to_bytes());
            }
            Kind::Seal { next } => into[..8].copy_from_slice(&next.to_le_bytes()),
        }
    }

    fn read(tag: u8, from: &[u8]) -> Result<(Kind, usize), Malformed> {
        let need = |needs: usize| from.get(..needs).ok_or(Malformed::TooShort { needs, has: from.len() });
        let hash = |bytes: &[u8]| {
            let mut hash = [0; 16];
            hash.copy_from_slice(&bytes[8..24]);
            hash
        };
        let kind = match tag {
            1 => Kind::Part,
            2 => {
                let fixed = need(24)?;
                Kind::Commit { seq: Seq::from_bytes(u64_at(fixed, 0).to_le_bytes()), content: hash(fixed) }
            }
            3 => {
                let fixed = need(CHECKPOINT)?;
                let mut child = [0; Child::BYTES];
                child.copy_from_slice(&fixed[25..25 + Child::BYTES]);
                let height = fixed[25 + Child::BYTES];
                let root = match fixed[24] {
                    0 if fixed[25..SPACE].iter().all(|byte| *byte == 0) => None,
                    1 if height > 0 && child.iter().take(6).any(|byte| *byte != 0) => {
                        Some((Child::read(&child), height))
                    }
                    _ => return Err(Malformed::Reserved),
                };
                let spill = fixed[SPACE..].first_chunk::<{ Spill::BYTES }>().expect("a checkpoint's bytes");
                let space = match spill.iter().all(|byte| *byte == 0) {
                    true => None,
                    false => Some(Some(Spill::read(spill)).filter(Spill::is_one).ok_or(Malformed::Reserved)?),
                };
                let seq = Seq::from_bytes(u64_at(fixed, 0).to_le_bytes());
                let before = Seq::from_bytes(u64_at(fixed, BEFORE).to_le_bytes());
                Kind::Checkpoint { seq, content: hash(fixed), root, space, before }
            }
            4 => {
                let fixed = need(16)?;
                let seq = |at: usize| Seq::from_bytes(u64_at(fixed, at).to_le_bytes());
                Kind::Epoch { stands_on: seq(0), before: seq(8) }
            }
            5 => Kind::Seal { next: u64_at(need(8)?, 0) },
            6 => Kind::Vouch,
            other => return Err(Malformed::RecordKind(other)),
        };
        let fixed = kind.fixed();
        Ok((kind, fixed))
    }
}

/// Where in what a checkpoint carries its space is named.
const SPACE: usize = 8 + 16 + 1 + Child::BYTES + 1;
/// Where in it what is before it is.
const BEFORE: usize = SPACE + Spill::BYTES;
/// How many bytes a checkpoint carries.
const CHECKPOINT: usize = BEFORE + 8;

/// One thing replay does again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op<'r> {
    /// Put a value under a key, over whatever is there.
    Put {
        /// The tree's name.
        tree: &'r [u8],
        /// The key.
        key: &'r [u8],
        /// The value.
        value: &'r [u8],
    },
    /// Take a key away.
    Delete {
        /// The tree's name.
        tree: &'r [u8],
        /// The key.
        key: &'r [u8],
    },
    /// Take every key of a range away.
    DeleteRange {
        /// The tree's name.
        tree: &'r [u8],
        /// Where the range begins.
        start: Bound<&'r [u8]>,
        /// Where it ends.
        end: Bound<&'r [u8]>,
    },
    /// Make a tree.
    Create {
        /// Its name.
        tree: &'r [u8],
        /// The summaries it keeps.
        layout: Layout,
    },
    /// Take a tree away, with everything in it.
    Drop {
        /// Its name.
        tree: &'r [u8],
    },
    /// Give a tree another name.
    Rename {
        /// The name it has.
        from: &'r [u8],
        /// The name it is to have.
        to: &'r [u8],
    },
    /// Give each of two trees what the other holds.
    Swap {
        /// One.
        one: &'r [u8],
        /// The other.
        other: &'r [u8],
    },
    /// Where an epoch ended: the place of its last commit in the history. An epoch commit carries it.
    Ended {
        /// The epoch.
        epoch: u32,
        /// The place of its last commit.
        place: u32,
    },
    /// Put under a key a value that lies in pages of its own already, written and synced: what was staged, linked.
    Link {
        /// The tree's name.
        tree: &'r [u8],
        /// The key.
        key: &'r [u8],
        /// Where the value lies, how long it is, and what it hashes to.
        value: Spill,
    },
    /// Put bytes after a key's value: the value with them at its end, or them alone if the key had none.
    Append {
        /// The tree's name.
        tree: &'r [u8],
        /// The key.
        key: &'r [u8],
        /// What goes at the end.
        bytes: &'r [u8],
    },
    /// Make a tree whose pages are written and synced already, in extents of their own: what was built aside, planted.
    Plant {
        /// The tree's name.
        tree: &'r [u8],
        /// What the catalog is to hold of it. It has a root, and no commit: what made it and last swapped it is the
        /// commit that plants it.
        root: Entry<'r>,
        /// The extents its pages lie in.
        extents: Extents<'r>,
    },
    /// The transaction changes how what it writes is stored, and not what it means.
    Maintains,
}

/// Extents of a data file, one after another as an operation carries them: each one's first page and how many pages
/// it is. There is at least one, and each is a page or more, past the header's page and short of the last page there
/// can be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Extents<'r>(&'r [u8]);

impl<'r> Extents<'r> {
    /// How many bytes an extent is stored in.
    pub const BYTES: usize = PageNumber::BYTES + 8;

    /// The extents `bytes` are, each as [`Extents::one`] has it.
    ///
    /// # Errors
    ///
    /// [`Malformed::Reserved`] for none, for bytes that are not a whole number of extents, and for an extent of no
    /// pages, at page zero, or past the last page there can be.
    pub fn read(bytes: &'r [u8]) -> Result<Extents<'r>, Malformed> {
        let extents = Extents(bytes);
        let sound = !bytes.is_empty() && bytes.len().is_multiple_of(Extents::BYTES);
        let each = |(first, pages): (PageNumber, u64)| {
            first.get() > 0 && pages > 0 && first.get().checked_add(pages).is_some_and(|end| end <= 1 << 48)
        };
        if sound && extents.iter().all(each) { Ok(extents) } else { Err(Malformed::Reserved) }
    }

    /// The bytes of one extent: its first page, then how many pages it is.
    #[must_use]
    pub fn one(first: PageNumber, pages: u64) -> [u8; Extents::BYTES] {
        let mut bytes = [0; Extents::BYTES];
        bytes[..PageNumber::BYTES].copy_from_slice(&first.to_bytes());
        bytes[PageNumber::BYTES..].copy_from_slice(&pages.to_le_bytes());
        bytes
    }

    /// Each extent: its first page and how many pages it is.
    pub fn iter(self) -> impl Iterator<Item = (PageNumber, u64)> + 'r {
        self.0.as_chunks::<{ Extents::BYTES }>().0.iter().map(|extent| {
            let first = PageNumber::from_bytes(*extent.first_chunk().expect("it is that long"));
            (first, u64_at(extent, PageNumber::BYTES))
        })
    }

    /// Their bytes.
    #[must_use]
    pub fn as_bytes(self) -> &'r [u8] {
        self.0
    }
}

impl Op<'_> {
    /// How many bytes it takes in a record.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let string = |bytes: &[u8]| 4 + bytes.len();
        let bound = |bound: &Bound<&[u8]>| match bound {
            Bound::Unbounded => 1,
            Bound::Included(key) | Bound::Excluded(key) => 1 + string(key),
        };
        1 + match self {
            Op::Put { tree, key, value } | Op::Append { tree, key, bytes: value } => {
                string(tree) + string(key) + string(value)
            }
            Op::Delete { tree, key } => string(tree) + string(key),
            Op::DeleteRange { tree, start, end } => string(tree) + bound(start) + bound(end),
            Op::Create { tree, .. } => string(tree) + LAYOUT,
            Op::Drop { tree } => string(tree),
            Op::Rename { from: one, to: other } | Op::Swap { one, other } => string(one) + string(other),
            Op::Ended { .. } => 8,
            Op::Maintains => 0,
            Op::Link { tree, key, .. } => string(tree) + string(key) + Spill::BYTES,
            Op::Plant { tree, root, extents } => string(tree) + 4 + root.bytes() + string(extents.0),
        }
    }

    fn tag(&self) -> u8 {
        match self {
            Op::Put { .. } => 1,
            Op::Delete { .. } => 2,
            Op::DeleteRange { .. } => 3,
            Op::Create { .. } => 4,
            Op::Drop { .. } => 5,
            Op::Rename { .. } => 6,
            Op::Swap { .. } => 7,
            Op::Ended { .. } => 8,
            Op::Link { .. } => 9,
            Op::Append { .. } => 10,
            Op::Plant { .. } => 11,
            Op::Maintains => 12,
        }
    }

    /// Write it at the start of `into`, which is the bytes it takes.
    fn write(&self, into: &mut [u8]) {
        let mut out = Out { into, at: 0 };
        out.bytes(&[self.tag()]);
        match *self {
            Op::Put { tree, key, value } | Op::Append { tree, key, bytes: value } => {
                out.string(tree);
                out.string(key);
                out.string(value);
            }
            Op::Delete { tree, key } => {
                out.string(tree);
                out.string(key);
            }
            Op::DeleteRange { tree, start, end } => {
                out.string(tree);
                for bound in [start, end] {
                    match bound {
                        Bound::Unbounded => out.bytes(&[0]),
                        Bound::Included(key) => {
                            out.bytes(&[1]);
                            out.string(key);
                        }
                        Bound::Excluded(key) => {
                            out.bytes(&[2]);
                            out.string(key);
                        }
                    }
                }
            }
            Op::Create { tree, layout } => {
                out.string(tree);
                out.bytes(&layout_bytes(layout));
            }
            Op::Drop { tree } => out.string(tree),
            Op::Rename { from: one, to: other } | Op::Swap { one, other } => {
                out.string(one);
                out.string(other);
            }
            Op::Ended { epoch, place } => {
                out.bytes(&epoch.to_le_bytes());
                out.bytes(&place.to_le_bytes());
            }
            Op::Link { tree, key, value } => {
                out.string(tree);
                out.string(key);
                let mut spill = [0; Spill::BYTES];
                value.write(&mut spill);
                out.bytes(&spill);
            }
            Op::Plant { tree, root, extents } => {
                out.string(tree);
                let mut entry = [0; Entry::MOST];
                let written = root.write(&mut entry).expect("a tree planted is one a catalog may hold");
                out.string(&entry[..written]);
                out.string(extents.0);
            }
            Op::Maintains => {}
        }
        debug_assert_eq!(out.at, out.into.len(), "an operation is the bytes it says it takes");
    }
}

/// Bytes being written one after another.
struct Out<'o> {
    into: &'o mut [u8],
    at: usize,
}

impl Out<'_> {
    fn bytes(&mut self, bytes: &[u8]) {
        self.into[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    /// A byte string: its length, then it. A record is at most [`Record::MOST`] bytes, so the length fits.
    fn string(&mut self, bytes: &[u8]) {
        self.bytes(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_le_bytes());
        self.bytes(bytes);
    }
}

/// How many bytes a layout takes in an operation.
const LAYOUT: usize = 7;

fn layout_bytes(layout: Layout) -> [u8; LAYOUT] {
    let mut bytes = [0; LAYOUT];
    for (bit, field, at) in [(1, layout.sum, 1), (2, layout.least_and_greatest, 4)] {
        if let Some(field) = field {
            bytes[0] |= bit;
            bytes[at..at + 2].copy_from_slice(&field.at.to_le_bytes());
            bytes[at + 2] = field.width;
        }
    }
    bytes
}

fn layout_read(bytes: &[u8]) -> Result<Layout, Malformed> {
    if bytes[0] & !3 != 0 {
        return Err(Malformed::Reserved);
    }
    let field = |bit: u8, at: usize| {
        let field = Field { at: u16_at(bytes, at), width: bytes[at + 2] };
        match bytes[0] & bit != 0 {
            true => Ok(Some(field)),
            false if field == (Field { at: 0, width: 0 }) => Ok(None),
            false => Err(Malformed::Reserved),
        }
    };
    let layout = Layout { sum: field(1, 1)?, least_and_greatest: field(2, 4)? };
    if layout.is_sound() { Ok(layout) } else { Err(Malformed::Reserved) }
}

/// The operations of a record, in the order they were written.
#[derive(Clone, Debug)]
pub struct Ops<'r> {
    rest: &'r [u8],
}

impl<'r> Ops<'r> {
    fn take(&mut self, needs: usize) -> Result<&'r [u8], Malformed> {
        let (taken, rest) = self.rest.split_at_checked(needs).ok_or(Malformed::OutOfPage)?;
        self.rest = rest;
        Ok(taken)
    }

    fn string(&mut self) -> Result<&'r [u8], Malformed> {
        let len = u32_at(self.take(4)?, 0) as usize;
        self.take(len)
    }

    fn bound(&mut self) -> Result<Bound<&'r [u8]>, Malformed> {
        match self.take(1)?[0] {
            0 => Ok(Bound::Unbounded),
            1 => Ok(Bound::Included(self.string()?)),
            2 => Ok(Bound::Excluded(self.string()?)),
            _ => Err(Malformed::Reserved),
        }
    }

    fn op(&mut self) -> Result<Op<'r>, Malformed> {
        Ok(match self.take(1)?[0] {
            1 => Op::Put { tree: self.string()?, key: self.string()?, value: self.string()? },
            2 => Op::Delete { tree: self.string()?, key: self.string()? },
            3 => Op::DeleteRange { tree: self.string()?, start: self.bound()?, end: self.bound()? },
            4 => Op::Create { tree: self.string()?, layout: layout_read(self.take(LAYOUT)?)? },
            5 => Op::Drop { tree: self.string()? },
            6 => Op::Rename { from: self.string()?, to: self.string()? },
            7 => Op::Swap { one: self.string()?, other: self.string()? },
            8 => {
                let both = self.take(8)?;
                Op::Ended { epoch: u32_at(both, 0), place: u32_at(both, 4) }
            }
            9 => {
                let (tree, key) = (self.string()?, self.string()?);
                let spill = self.take(Spill::BYTES)?.first_chunk::<{ Spill::BYTES }>().expect("it is that long");
                // A value that lies in pages of its own is longer than any cell holds, and somewhere in the file.
                let value = Some(Spill::read(spill)).filter(|value| value.is_one() && value.len > 1024);
                Op::Link { tree, key, value: value.ok_or(Malformed::Reserved)? }
            }
            10 => Op::Append { tree: self.string()?, key: self.string()?, bytes: self.string()? },
            11 => {
                let (tree, root) = (self.string()?, Entry::read(self.string()?)?);
                // It has a root, and the commit is what made and swapped it.
                if root.root.is_none() || root.created != Seq::NONE || root.swapped != Seq::NONE {
                    return Err(Malformed::Reserved);
                }
                Op::Plant { tree, root, extents: Extents::read(self.string()?)? }
            }
            12 => Op::Maintains,
            other => return Err(Malformed::OpKind(other)),
        })
    }
}

/// A record's operations were each read when the record was, so every one is there to be had again.
impl<'r> Iterator for Ops<'r> {
    type Item = Op<'r>;

    fn next(&mut self) -> Option<Op<'r>> {
        if self.rest.is_empty() { None } else { self.op().ok() }
    }
}

/// A record, read.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Record<'r> {
    /// What it is, with what its kind carries.
    pub kind: Kind,
    /// The epoch of the session that appended it.
    pub epoch: u32,
    /// The durable sequence number published when it was appended.
    pub durable: Seq,
    /// The chain hash of the record before it.
    pub follows: Hash128,
    ops: &'r [u8],
    bytes: &'r [u8],
}

/// How many bytes a record's header is.
const HEADER: usize = 40;

impl<'r> Record<'r> {
    /// The most bytes a record is.
    pub const MOST: usize = 1 << 20;

    /// The most bytes of operations a record holds, whatever its kind: its most, less its header and what a commit
    /// record carries of its own, a sequence number and a content hash.
    pub const OPS: usize = Record::MOST - HEADER - 8 - 16;

    /// The record `from` begins with, if it is whole. What follows it in `from` is not its concern.
    ///
    /// # Errors
    ///
    /// In this order: too few bytes for a header; a length less than a header ([`Malformed::Reserved`]) or more
    /// than [`Record::MOST`] ([`Malformed::OverLimit`]); too few bytes for that length; a checksum that is not the
    /// bytes'; a kind there is not, or what the kind carries not being what it can be; a byte kept zero that is
    /// not; a commit numbered in another epoch than the record's own; bytes after it, for a kind that carries no
    /// operations; and any operation that is not one. So a record that is read is one a writer writes.
    pub fn read(from: &'r [u8]) -> Result<Record<'r>, Malformed> {
        let header = first::<HEADER>(from)?;
        let len = u32_at(header, 0) as usize;
        if len < HEADER {
            return Err(Malformed::Reserved);
        }
        if len > Record::MOST {
            return Err(Malformed::OverLimit);
        }
        let bytes = from.get(..len).ok_or(Malformed::TooShort { needs: len, has: from.len() })?;
        let carried = u32_at(bytes, 4);
        let computed = crc32c(crc32c(crc32c(0, &bytes[..4]), &[0; 4]), &bytes[8..]);
        if carried != computed {
            return Err(Malformed::Checksum { carried, computed });
        }
        let (kind, fixed) = Kind::read(bytes[8], &bytes[HEADER..])?;
        if bytes[9..12] != [0; 3] {
            return Err(Malformed::Reserved);
        }
        // A commit is numbered in the session that appends it. A checkpoint's commit may be of any epoch before, and an
        // epoch starts on one of an epoch before it. What is before a checkpoint is older.
        let older = |before: Seq, seq: Seq| before == Seq::NONE || before < seq;
        let numbered = match kind {
            Kind::Commit { seq, .. } => seq.epoch() == u32_at(bytes, 12),
            Kind::Checkpoint { seq, before, .. } => older(before, seq),
            Kind::Epoch { stands_on, before } => stands_on.epoch() < u32_at(bytes, 12) && older(before, stands_on),
            Kind::Part | Kind::Seal { .. } | Kind::Vouch => true,
        };
        if !numbered {
            return Err(Malformed::Reserved);
        }
        let ops = &bytes[HEADER + fixed..];
        if !kind.has_ops() && !ops.is_empty() {
            return Err(Malformed::Reserved);
        }
        let mut follows = [0; 16];
        follows.copy_from_slice(&bytes[24..40]);
        let record = Record {
            kind,
            epoch: u32_at(bytes, 12),
            durable: Seq::from_bytes(u64_at(bytes, 16).to_le_bytes()),
            follows,
            ops,
            bytes,
        };
        let mut ops = record.ops();
        while !ops.rest.is_empty() {
            ops.op()?;
        }
        Ok(record)
    }

    /// Its operations, in order.
    #[must_use]
    pub fn ops(&self) -> Ops<'r> {
        Ops { rest: self.ops }
    }

    /// How many bytes it is: where the next record begins.
    #[must_use]
    pub fn bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Its chain hash: what the record after it carries as the one it follows.
    #[must_use]
    pub fn chain(&self) -> Hash128 {
        chain(self.bytes)
    }
}

/// The chain hash of a record, from its bytes.
#[must_use]
pub fn chain(record: &[u8]) -> Hash128 {
    Blake3::of(record)
}

/// Why a record would not take what it was given.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// There is no room for it, in the bytes given or within [`Record::MOST`].
    Full,
    /// The record is of a kind that carries no operations.
    NoOps,
}

/// A record being written into bytes it was given.
#[derive(Debug)]
pub struct Writer<'w> {
    into: &'w mut [u8],
    at: usize,
    has_ops: bool,
}

impl<'w> Writer<'w> {
    /// Begin a record of `kind` at the start of `into`.
    ///
    /// # Errors
    ///
    /// [`Refused::Full`] if `into` has no room for its header and what its kind carries.
    pub fn new(
        into: &'w mut [u8],
        kind: Kind,
        epoch: u32,
        durable: Seq,
        follows: Hash128,
    ) -> Result<Writer<'w>, Refused> {
        let at = HEADER + kind.fixed();
        let head = into.get_mut(..at).ok_or(Refused::Full)?;
        head.fill(0);
        head[8] = kind.tag();
        head[12..16].copy_from_slice(&epoch.to_le_bytes());
        head[16..24].copy_from_slice(&durable.to_bytes());
        head[24..40].copy_from_slice(&follows);
        kind.write(&mut head[HEADER..]);
        Ok(Writer { into, at, has_ops: kind.has_ops() })
    }

    /// How many more bytes of operations it has room for.
    #[must_use]
    pub fn room(&self) -> usize {
        self.into.len().min(Record::MOST) - self.at
    }

    /// Add an operation.
    ///
    /// # Errors
    ///
    /// [`Refused::NoOps`] for a record of a kind that carries none, and [`Refused::Full`] if it does not fit.
    /// Nothing is then written.
    pub fn push(&mut self, op: &Op<'_>) -> Result<(), Refused> {
        if !self.has_ops {
            return Err(Refused::NoOps);
        }
        let bytes = op.bytes();
        if bytes > self.room() {
            return Err(Refused::Full);
        }
        op.write(&mut self.into[self.at..self.at + bytes]);
        self.at += bytes;
        Ok(())
    }

    /// Close the record: say its length and seal it. How many bytes it is.
    #[must_use]
    pub fn finish(self) -> usize {
        let record = &mut self.into[..self.at];
        record[..4].copy_from_slice(&(self.at as u32).to_le_bytes());
        record[4..8].fill(0);
        let checksum = crc32c(0, record);
        record[4..8].copy_from_slice(&checksum.to_le_bytes());
        self.at
    }
}

#[cfg(test)]
mod tests {
    use core::ops::Bound;

    use super::{Extents, Kind, MAGIC, Op, Record, Refused, Segment, Writer, chain};
    use crate::branch::Child;
    use crate::catalog::{Entry, Field, Layout};
    use crate::file::Database;
    use crate::hash::{Blake3, crc32c};
    use crate::leaf::Spill;
    use crate::seq::Seq;
    use crate::{Malformed, PageNumber};

    const WHICH: Database =
        [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF];
    const FOLLOWS: [u8; 16] =
        [0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF];
    const CONTENT: [u8; 16] =
        [0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF];

    /// Every byte a record is made of, past the record's own checksum, is up to whoever wrote it. So a record
    /// whose bytes were changed by hand is made to carry the checksum of what it now is, to be read as far as the
    /// check after that.
    fn reseal(record: &mut [u8]) {
        record[4..8].fill(0);
        let checksum = crc32c(0, record);
        record[4..8].copy_from_slice(&checksum.to_le_bytes());
    }

    /// A record carries the checksum of itself with that field taken as zero.
    fn sealed(record: &[u8]) -> bool {
        let carried = u32::from_le_bytes([record[4], record[5], record[6], record[7]]);
        carried == crc32c(crc32c(crc32c(0, &record[..4]), &[0; 4]), &record[8..])
    }

    /// A part record holding `raw` after its header as if it were operations, sealed: how many bytes it is.
    fn part_holding(into: &mut [u8], raw: &[u8]) -> usize {
        let len = Writer::new(into, Kind::Part, 1, Seq::NONE, FOLLOWS).expect("there is room").finish();
        into[len..len + raw.len()].copy_from_slice(raw);
        let len = len + raw.len();
        into[..4].copy_from_slice(&u32::try_from(len).expect("a test's record is small").to_le_bytes());
        reseal(&mut into[..len]);
        len
    }

    #[test]
    fn the_bytes_of_a_segment_s_header() {
        let segment = Segment { database: WHICH, number: 7 };
        let bytes = segment.to_bytes();
        assert_eq!(
            bytes[..40],
            [
                b'h', b'w', b'j', b'o', b'u', b'r', b'n', b'l', // what a segment begins with
                7, 0, 0, 0, // version 7
                0, 0, 0, 0, // kept zero
                0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, // which database,
                0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF, // sixteen bytes of it
                7, 0, 0, 0, 0, 0, 0, 0, // segment 7
            ]
        );
        assert_eq!(bytes[40..], crc32c(0, &bytes[..40]).to_le_bytes());
        assert_eq!(Segment::from_bytes(&bytes), Ok(segment));
        // What follows it is the segment's records, and not its concern.
        let mut file = [0x5A; 64];
        file[..Segment::BYTES].copy_from_slice(&bytes);
        assert_eq!(Segment::from_bytes(&file), Ok(segment));
        assert_eq!(MAGIC, *b"hwjournl");
    }

    #[test]
    fn a_segment_s_header_that_is_not_one_is_refused_and_says_why() {
        let bytes = Segment { database: WHICH, number: u64::MAX }.to_bytes();
        assert_eq!(Segment::from_bytes(&bytes[..43]), Err(Malformed::TooShort { needs: 44, has: 43 }));
        // A data file is not a segment, whatever its checksum.
        let mut other = bytes;
        other[..8].copy_from_slice(b"hardwood");
        assert_eq!(Segment::from_bytes(&other), Err(Malformed::NotAJournal));
        for at in 8..Segment::BYTES {
            let mut torn = bytes;
            torn[at] ^= 0x10;
            assert!(matches!(Segment::from_bytes(&torn), Err(Malformed::Checksum { .. })), "byte {at}");
        }
        let resealed = |change: &dyn Fn(&mut [u8; Segment::BYTES])| {
            let mut changed = bytes;
            change(&mut changed);
            let checksum = crc32c(0, &changed[..40]);
            changed[40..].copy_from_slice(&checksum.to_le_bytes());
            Segment::from_bytes(&changed)
        };
        for other in [0, 1, 2, 3, 4, 5, 6, 8] {
            let read = resealed(&move |bytes| bytes[8] = other);
            assert_eq!(read, Err(Malformed::UnknownVersion(u32::from(other))));
        }
        assert_eq!(resealed(&|bytes| bytes[15] = 1), Err(Malformed::Reserved));
        // A version this build does not have says nothing of which bytes it keeps zero.
        assert_eq!(resealed(&|bytes| (bytes[8], bytes[12]) = (8, 1)), Err(Malformed::UnknownVersion(8)));
        assert_eq!(resealed(&|_| ()), Ok(Segment { database: WHICH, number: u64::MAX }));
    }

    const PUT: Op<'static> = Op::Put { tree: b"t", key: b"k", value: b"vv" };
    const DELETE: Op<'static> = Op::Delete { tree: b"t", key: b"k" };

    /// A commit of a put and a delete, byte for byte, with its own checksum left zero.
    const COMMIT: [u8; 92] = [
        92, 0, 0, 0, // ninety-two bytes
        0, 0, 0, 0, // its checksum, held below
        2, 0, 0, 0, // a commit, and three bytes kept zero
        2, 0, 0, 0, // appended in epoch 2
        3, 0, 0, 0, 2, 0, 0, 0, // when 2.3 was durable
        0xF0, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, // following the record
        0xF8, 0xF9, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE, 0xFF, // whose chain hash this is
        5, 0, 0, 0, 2, 0, 0, 0, // commit 2.5
        0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, // the content hash
        0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF, // as of it
        1, 1, 0, 0, 0, b't', 1, 0, 0, 0, b'k', 2, 0, 0, 0, b'v', b'v', // put vv under k in t
        2, 1, 0, 0, 0, b't', 1, 0, 0, 0, b'k', // take k from t
    ];

    fn commit(into: &mut [u8]) -> usize {
        let kind = Kind::Commit { seq: Seq::new(2, 5), content: CONTENT };
        let mut writer = Writer::new(into, kind, 2, Seq::new(2, 3), FOLLOWS).expect("there is room");
        writer.push(&PUT).expect("there is room");
        writer.push(&DELETE).expect("there is room");
        writer.finish()
    }

    #[test]
    fn the_bytes_of_a_commit_record() {
        let mut into = [0x5A; 128];
        let len = commit(&mut into);
        assert_eq!(len, 92);
        let mut held = into;
        held[4..8].fill(0);
        assert_eq!(held[..92], COMMIT);
        assert!(sealed(&into[..92]));
        // Read from where it begins, whatever follows it.
        let record = Record::read(&into).expect("it is whole");
        assert_eq!(record.kind, Kind::Commit { seq: Seq::new(2, 5), content: CONTENT });
        assert_eq!((record.epoch, record.durable, record.follows), (2, Seq::new(2, 3), FOLLOWS));
        assert_eq!(record.bytes(), 92);
        let mut ops = record.ops();
        assert_eq!((ops.next(), ops.next(), ops.next()), (Some(PUT), Some(DELETE), None));
    }

    #[test]
    fn a_record_s_chain_hash_is_of_all_of_it_and_the_next_carries_it() {
        let mut into = [0; 256];
        let len = commit(&mut into);
        let first = Record::read(&into[..len]).expect("it is whole");
        assert_eq!(first.chain(), Blake3::of(&into[..len]));
        assert_eq!(chain(&into[..len]), first.chain());
        let follows = first.chain();
        let mut next = [0; 64];
        let len =
            Writer::new(&mut next, Kind::Epoch { stands_on: Seq::NONE, before: Seq::NONE }, 3, Seq::new(2, 5), follows)
                .expect("there is room")
                .finish();
        assert_eq!(Record::read(&next[..len]).map(|record| record.follows), Ok(follows));
        // Its own checksum is part of what is hashed: two records that differ only there do not chain alike.
        let mut other = into;
        other[4] ^= 1;
        assert_ne!(chain(&other[..92]), follows);
    }

    #[test]
    fn the_bytes_of_each_operation() {
        let entry = |created: u64, swapped: u64| Entry {
            root: Some((PageNumber::new(0x0A0B).expect("a page"), 0x1122_3344, Seq::from_bytes(5u64.to_le_bytes()))),
            swapped: Seq::from_bytes(swapped.to_le_bytes()),
            height: 2,
            count: 300,
            hash: [0xCD; 16],
            created: Seq::from_bytes(created.to_le_bytes()),
            layout: Layout { sum: Some(Field { at: 0, width: 8 }), least_and_greatest: None },
            summary: &[0xEE; 16],
        };
        let mut extents = [0; 2 * Extents::BYTES];
        extents[..Extents::BYTES].copy_from_slice(&Extents::one(PageNumber::new(0x0A00).expect("a page"), 16));
        extents[Extents::BYTES..].copy_from_slice(&Extents::one(PageNumber::new(0x0B00).expect("a page"), 0x0102));
        let plant =
            Op::Plant { tree: b"t", root: entry(0, 0), extents: Extents::read(&extents).expect("they are extents") };
        let parts: [&[u8]; 10] = [
            &[11, 1, 0, 0, 0, b't', 82, 0, 0, 0], // a tree t, its entry 82 bytes:
            &[0x0B, 0x0A, 0, 0, 0, 0, 0x44, 0x33, 0x22, 0x11, 5, 0, 0, 0, 0, 0, 0, 0], // its root,
            &[0; 8],                              // swapped by no commit,
            &[44, 1, 0, 0, 0, 0, 0, 0],           // 300 keys,
            &[0xCD; 16],                          // their hash,
            &[0; 8],                              // made by no commit,
            &[1, 0, 0, 8, 0, 0, 0, 2],            // summing 8 bytes at 0, two levels,
            &[0xEE; 16],                          // its summary;
            &[28, 0, 0, 0, 0, 0x0A, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0], // in 16 pages from 0x0A00
            &[0, 0x0B, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0], // and 0x0102 from 0x0B00
        ];
        let mut planted = [0; 124];
        let mut at = 0;
        for part in parts {
            planted[at..at + part.len()].copy_from_slice(part);
            at += part.len();
        }
        assert_eq!(at, planted.len());
        let ops: [(Op<'_>, &[u8]); 13] = [
            (Op::Maintains, &[12]),
            (
                Op::DeleteRange { tree: b"t", start: Bound::Included(b"a"), end: Bound::Unbounded },
                &[3, 1, 0, 0, 0, b't', 1, 1, 0, 0, 0, b'a', 0],
            ),
            (
                Op::DeleteRange { tree: b"", start: Bound::Unbounded, end: Bound::Excluded(b"z") },
                &[3, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, b'z'],
            ),
            (
                Op::Create {
                    tree: b"t",
                    layout: Layout {
                        sum: Some(Field { at: 0x0102, width: 8 }),
                        least_and_greatest: Some(Field { at: 3, width: 16 }),
                    },
                },
                &[4, 1, 0, 0, 0, b't', 3, 2, 1, 8, 3, 0, 16],
            ),
            (Op::Create { tree: b"t", layout: Layout::default() }, &[4, 1, 0, 0, 0, b't', 0, 0, 0, 0, 0, 0, 0]),
            (
                Op::Create {
                    tree: b"t",
                    layout: Layout { sum: None, least_and_greatest: Some(Field { at: 9, width: 1 }) },
                },
                &[4, 1, 0, 0, 0, b't', 2, 0, 0, 0, 9, 0, 1],
            ),
            (Op::Drop { tree: b"t" }, &[5, 1, 0, 0, 0, b't']),
            (Op::Rename { from: b"a", to: b"bc" }, &[6, 1, 0, 0, 0, b'a', 2, 0, 0, 0, b'b', b'c']),
            (Op::Swap { one: b"a", other: b"bc" }, &[7, 1, 0, 0, 0, b'a', 2, 0, 0, 0, b'b', b'c']),
            (Op::Ended { epoch: 0x0102_0304, place: 9 }, &[8, 4, 3, 2, 1, 9, 0, 0, 0]),
            (
                Op::Link {
                    tree: b"t",
                    key: b"k",
                    value: Spill {
                        len: 0x1234,
                        page: PageNumber::new(7).expect("a page"),
                        hash: [0xAB; 16],
                        head: false,
                    },
                },
                &[
                    9, 1, 0, 0, 0, b't', 1, 0, 0, 0, b'k', // linked under k in t,
                    0x34, 0x12, 0, 0, 0, 0, 0, 0, // 0x1234 bytes
                    7, 0, 0, 0, 0, 0, // from page 7,
                    0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB, 0xAB,
                    0xAB, // hashing to this
                ],
            ),
            (
                Op::Append { tree: b"t", key: b"k", bytes: b"more" },
                &[10, 1, 0, 0, 0, b't', 1, 0, 0, 0, b'k', 4, 0, 0, 0, b'm', b'o', b'r', b'e'],
            ),
            (plant, &planted[..]),
        ];
        for (op, bytes) in ops {
            assert_eq!(op.bytes(), bytes.len(), "{op:?}");
            let mut into = [0; 256];
            let mut writer = Writer::new(&mut into, Kind::Part, 1, Seq::NONE, FOLLOWS).expect("there is room");
            let room = writer.room();
            writer.push(&op).expect("there is room");
            assert_eq!(writer.room(), room - bytes.len());
            let len = writer.finish();
            assert_eq!(&into[40..len], bytes, "{op:?}");
            let record = Record::read(&into[..len]).expect("it is whole");
            let mut read = record.ops();
            assert_eq!((read.next(), read.next()), (Some(op), None));
        }
        assert_eq!(PUT.bytes(), 17);
        assert_eq!(DELETE.bytes(), 11);
    }

    /// Where a checkpoint's commit's space is said to be, in the tests.
    const SPACE_AT: Spill = Spill {
        len: 8192,
        page: match PageNumber::new(7) {
            Some(page) => page,
            None => panic!("7 is a page"),
        },
        hash: [0xE0; 16],
        head: false,
    };

    fn root() -> (Child, u8) {
        let child = Child {
            page: PageNumber::new(9).expect("it is a page"),
            checksum: 0x1122_3344,
            stamp: Seq::new(1, 2),
            interval: Seq::new(1, 1),
            count: 4,
            hash: [0xD0; 16],
        };
        (child, 3)
    }

    #[test]
    fn the_bytes_of_a_checkpoint_an_epoch_and_a_seal() {
        let kinds: [(Kind, u8, &[u8]); 5] = [
            (
                Kind::Checkpoint {
                    seq: Seq::new(1, 2),
                    content: CONTENT,
                    root: Some(root()),
                    space: Some(SPACE_AT),
                    before: Seq::new(1, 1),
                },
                3,
                &[
                    2, 0, 0, 0, 1, 0, 0, 0, // of commit 1.2
                    0xC0, 0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xCB, 0xCC, 0xCD, 0xCE, 0xCF,
                    1, // with a catalog,
                    9, 0, 0, 0, 0, 0, // whose root is page 9,
                    0x44, 0x33, 0x22, 0x11, // which carries this checksum
                    2, 0, 0, 0, 1, 0, 0, 0, // and stamp 1.2,
                    1, 0, 0, 0, 1, 0, 0, 0, // whose keys were last changed by 1.1,
                    4, 0, 0, 0, 0, 0, 0, 0, // which names four trees
                    0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, // with this hash
                    0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, 0xD0, //
                    3,    // in three levels
                    0, 0x20, 0, 0, 0, 0, 0, 0, // its space is 8192 bytes
                    7, 0, 0, 0, 0, 0, // from page 7,
                    0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, // hashing to this
                    0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, 0xE0, //
                    1, 0, 0, 0, 1, 0, 0, 0, // before it is the one of commit 1.1
                ],
            ),
            (
                Kind::Checkpoint { seq: Seq::NONE, content: [0; 16], root: None, space: None, before: Seq::NONE },
                3,
                &[0; 114],
            ),
            (
                Kind::Epoch { stands_on: Seq::new(3, 2), before: Seq::new(2, 1) },
                4,
                &[2, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0],
            ),
            (Kind::Seal { next: 0x0102 }, 5, &[2, 1, 0, 0, 0, 0, 0, 0]),
            // A vouch carries its header alone: the durable number is in it.
            (Kind::Vouch, 6, &[]),
        ];
        for (kind, tag, bytes) in kinds {
            let mut into = [0x5A; 160];
            let mut writer = Writer::new(&mut into, kind, 4, Seq::new(3, 3), FOLLOWS).expect("there is room");
            // These carry no operations.
            assert_eq!(writer.push(&DELETE), Err(Refused::NoOps));
            let len = writer.finish();
            assert_eq!(len, 40 + bytes.len());
            assert_eq!(into[8..16], [tag, 0, 0, 0, 4, 0, 0, 0]);
            assert_eq!((&into[16..24], &into[24..40]), (&Seq::new(3, 3).to_bytes()[..], &FOLLOWS[..]));
            assert_eq!(&into[40..len], bytes, "{kind:?}");
            let record = Record::read(&into[..len]).expect("it is whole");
            assert_eq!((record.kind, record.epoch, record.durable), (kind, 4, Seq::new(3, 3)));
            assert_eq!(record.ops().next(), None);
        }
        let mut into = [0; 64];
        let len = Writer::new(&mut into, Kind::Part, 1, Seq::NONE, FOLLOWS).expect("there is room").finish();
        assert_eq!((len, into[8]), (40, 1));
        assert_eq!(Record::read(&into[..len]).map(|record| record.kind), Ok(Kind::Part));
    }

    #[test]
    fn a_record_cut_short_anywhere_is_not_whole() {
        let mut into = [0; 92];
        commit(&mut into);
        for has in 0..40 {
            assert_eq!(Record::read(&into[..has]), Err(Malformed::TooShort { needs: 40, has }));
        }
        for has in 40..92 {
            assert_eq!(Record::read(&into[..has]), Err(Malformed::TooShort { needs: 92, has }));
        }
        assert!(Record::read(&into).is_ok());
    }

    #[test]
    fn a_record_with_any_bit_changed_is_refused() {
        let mut into = [0; 92];
        commit(&mut into);
        for at in 0..92 {
            for bit in 0..8 {
                let mut torn = into;
                torn[at] ^= 1 << bit;
                assert!(Record::read(&torn).is_err(), "byte {at}, bit {bit}");
            }
        }
    }

    #[test]
    fn a_record_s_length_is_from_a_header_to_the_most_a_record_is() {
        static NOTHING: [u8; Record::MOST] = [0; Record::MOST];
        let mut into = [0; Record::MOST + 64];
        let mut writer = Writer::new(&mut into, Kind::Part, 1, Seq::NONE, FOLLOWS).expect("there is room");
        // Bytes past the most a record is are no room.
        assert_eq!(writer.room(), Record::MOST - 40);
        let fills = Op::Put { tree: b"", key: b"", value: &NOTHING[..Record::MOST - 40 - 13] };
        assert_eq!(
            writer.push(&Op::Put { tree: b"", key: b"", value: &NOTHING[..Record::MOST - 40 - 12] }),
            Err(Refused::Full)
        );
        assert_eq!(writer.room(), Record::MOST - 40);
        writer.push(&fills).expect("it fits exactly");
        assert_eq!(writer.room(), 0);
        assert_eq!(writer.push(&Op::Drop { tree: b"" }), Err(Refused::Full));
        assert_eq!(writer.finish(), Record::MOST);
        assert!(Record::read(&into).is_ok_and(|record| record.bytes() == Record::MOST));
        // One byte more is a length no record has, said before anything else is looked at.
        into[..4].copy_from_slice(&u32::try_from(Record::MOST + 1).expect("it fits").to_le_bytes());
        assert_eq!(Record::read(&into), Err(Malformed::OverLimit));
        // And less than a header is a length no record has either.
        for len in [0, 1, 39] {
            let mut short = [0; 64];
            short[..4].copy_from_slice(&u32::to_le_bytes(len));
            reseal(&mut short[..40]);
            assert_eq!(Record::read(&short), Err(Malformed::Reserved), "{len}");
        }
    }

    #[test]
    fn a_writer_refuses_what_it_has_no_room_for_and_writes_nothing_of_it() {
        let kind = Kind::Commit { seq: Seq::new(1, 1), content: CONTENT };
        assert!(matches!(Writer::new(&mut [0; 63], kind, 1, Seq::NONE, FOLLOWS), Err(Refused::Full)));
        let mut into = [0x5A; 64 + 17];
        let mut writer = Writer::new(&mut into, kind, 1, Seq::NONE, FOLLOWS).expect("there is room");
        assert_eq!(writer.room(), 17);
        let big = Op::Put { tree: b"t", key: b"k", value: b"vvv" };
        assert_eq!(writer.push(&big), Err(Refused::Full));
        writer.push(&PUT).expect("it fits exactly");
        assert_eq!(writer.finish(), 64 + 17);
        assert!(Record::read(&into).is_ok());
        let mut into = [0x5A; 64];
        let epoch = Kind::Epoch { stands_on: Seq::NONE, before: Seq::NONE };
        let writer = Writer::new(&mut into, epoch, 1, Seq::NONE, FOLLOWS).expect("there is room");
        assert_eq!(writer.finish(), 56);
        // Bytes past what the record took are left as they were.
        assert_eq!(into[56..], [0x5A; 8]);
    }

    #[test]
    fn a_record_whose_header_is_not_one_a_writer_writes_is_refused() {
        let changed = |change: &dyn Fn(&mut [u8])| {
            let mut into = [0; 128];
            let len = commit(&mut into);
            change(&mut into[..len]);
            reseal(&mut into[..len]);
            Record::read(&into[..len]).map(|_| ())
        };
        assert_eq!(changed(&|_| ()), Ok(()));
        assert_eq!(changed(&|record| record[8] = 0), Err(Malformed::RecordKind(0)));
        assert_eq!(changed(&|record| record[8] = 7), Err(Malformed::RecordKind(7)));
        for at in 9..12 {
            assert_eq!(changed(&|record| record[at] = 1), Err(Malformed::Reserved), "byte {at}");
        }
        // A checksum that is not the bytes' is said before anything they say.
        let mut into = [0; 128];
        let len = commit(&mut into);
        into[8] = 6;
        assert!(matches!(Record::read(&into[..len]), Err(Malformed::Checksum { .. })));
    }

    #[test]
    fn a_commit_is_numbered_in_the_epoch_that_appended_it_and_a_checkpoint_s_commit_in_any() {
        let record = |kind: Kind, epoch: u32| {
            let mut into = [0; 256];
            let len = Writer::new(&mut into, kind, epoch, Seq::NONE, FOLLOWS).expect("there is room").finish();
            Record::read(&into[..len]).map(|record| record.kind)
        };
        let commit = Kind::Commit { seq: Seq::new(3, 1), content: CONTENT };
        assert_eq!(record(commit, 3), Ok(commit));
        for epoch in [0, 2, 4, u32::MAX] {
            assert_eq!(record(commit, epoch), Err(Malformed::Reserved), "epoch {epoch}");
        }
        let checkpoint =
            Kind::Checkpoint { seq: Seq::new(3, 1), content: CONTENT, root: None, space: None, before: Seq::new(2, 9) };
        for epoch in [3, 4, 9] {
            assert_eq!(record(checkpoint, epoch), Ok(checkpoint), "epoch {epoch}");
        }
        // What is before a checkpoint is older than it.
        for (before, is) in
            [(Seq::NONE, true), (Seq::new(2, 9), true), (Seq::new(3, 1), false), (Seq::new(3, 2), false)]
        {
            let of = Kind::Checkpoint { seq: Seq::new(3, 1), content: CONTENT, root: None, space: None, before };
            assert_eq!(record(of, 3).is_ok(), is, "{before:?}");
            let starts = Kind::Epoch { stands_on: Seq::new(3, 1), before };
            assert_eq!(record(starts, 4).is_ok(), is, "{before:?}");
        }
        let starts = Kind::Epoch { stands_on: Seq::new(3, 1), before: Seq::new(1, 1) };
        for epoch in [4, 9, u32::MAX] {
            assert_eq!(record(starts, epoch), Ok(starts), "epoch {epoch}");
        }
        for epoch in [0, 2, 3] {
            assert_eq!(record(starts, epoch), Err(Malformed::Reserved), "epoch {epoch}");
        }
    }

    #[test]
    fn what_a_kind_carries_is_whole_and_nothing_follows_it_unless_it_is_operations() {
        let as_kind = |tag: u8, after: &[u8]| {
            let mut into = [0; 256];
            let len = part_holding(&mut into, after);
            into[8] = tag;
            reseal(&mut into[..len]);
            Record::read(&into[..len]).map(|record| record.kind)
        };
        assert_eq!(as_kind(2, &[0; 23]), Err(Malformed::TooShort { needs: 24, has: 23 }));
        assert_eq!(as_kind(3, &[0; 113]), Err(Malformed::TooShort { needs: 114, has: 113 }));
        assert_eq!(as_kind(5, &[0; 7]), Err(Malformed::TooShort { needs: 8, has: 7 }));
        assert_eq!(as_kind(4, &[0; 15]), Err(Malformed::TooShort { needs: 16, has: 15 }));
        assert_eq!(as_kind(4, &[0; 17]), Err(Malformed::Reserved));
        assert_eq!(as_kind(5, &[0; 9]), Err(Malformed::Reserved));
        assert_eq!(as_kind(3, &[0; 115]), Err(Malformed::Reserved));
        let empty = Kind::Checkpoint { seq: Seq::NONE, content: [0; 16], root: None, space: None, before: Seq::NONE };
        assert_eq!(as_kind(3, &[0; 114]), Ok(empty));
        // A commit and a part are followed by operations.
        let mut commit = [0; 25];
        commit[4] = 1; // numbered in epoch 1, as the record is
        assert_eq!(as_kind(2, &commit), Err(Malformed::OpKind(0)));
        assert_eq!(as_kind(1, &[5, 0, 0, 0, 0]), Ok(Kind::Part));

        let checkpoint = |change: &dyn Fn(&mut [u8; 114])| {
            let mut fixed = [0; 114];
            let (child, height) = root();
            fixed[24] = 1;
            child.write(&mut fixed[25..75]);
            fixed[75] = height;
            change(&mut fixed);
            as_kind(3, &fixed)
        };
        let seq = Seq::NONE;
        let with = |root, space| Ok(Kind::Checkpoint { seq, content: [0; 16], root, space, before: Seq::NONE });
        assert_eq!(checkpoint(&|_| ()), with(Some(root()), None));
        // A catalog has a root that is a page, and at least one level.
        assert_eq!(checkpoint(&|fixed| fixed[25] = 0), Err(Malformed::Reserved));
        assert_eq!(checkpoint(&|fixed| fixed[75] = 0), Err(Malformed::Reserved));
        let far = PageNumber::new(1 << 40).expect("it is a page");
        let far_root = Some((Child { page: far, ..root().0 }, 3));
        assert_eq!(checkpoint(&|fixed| (fixed[25], fixed[30]) = (0, 1)), with(far_root, None));
        // No catalog is said one way.
        assert_eq!(checkpoint(&|fixed| fixed[24] = 0), Err(Malformed::Reserved));
        let none = |at: usize| {
            checkpoint(&move |fixed: &mut [u8; 114]| {
                fixed[24..76].fill(0);
                fixed[at] = 1;
            })
        };
        assert_eq!(none(24), Err(Malformed::Reserved));
        for at in [25, 74, 75] {
            assert_eq!(none(at), Err(Malformed::Reserved), "byte {at}");
        }
        assert_eq!(checkpoint(&|fixed| fixed[24] = 2), Err(Malformed::Reserved));
        // A space is some bytes in pages that are not the file's own, or there is none and all 30 are zero.
        let named = |fixed: &mut [u8; 114]| SPACE_AT.write(&mut fixed[76..106]);
        assert_eq!(checkpoint(&named), with(Some(root()), Some(SPACE_AT)));
        assert_eq!(checkpoint(&|fixed| (named(fixed), fixed[84..90].fill(0)).0), Err(Malformed::Reserved));
        assert_eq!(checkpoint(&|fixed| (named(fixed), fixed[76..84].fill(0)).0), Err(Malformed::Reserved));
        assert_eq!(checkpoint(&|fixed| fixed[105] = 1), Err(Malformed::Reserved));
    }

    #[test]
    fn an_operation_that_is_not_one_is_refused() {
        let read = |raw: &[u8]| {
            let mut into = [0; 128];
            let len = part_holding(&mut into, raw);
            Record::read(&into[..len]).map(|_| ())
        };
        assert_eq!(read(&[5, 0, 0, 0, 0]), Ok(()));
        assert_eq!(read(&[0]), Err(Malformed::OpKind(0)));
        assert_eq!(read(&[13]), Err(Malformed::OpKind(13)));
        // An operation after one that is whole is held to the same.
        assert_eq!(read(&[5, 0, 0, 0, 0, 13]), Err(Malformed::OpKind(13)));
        // A link names a value longer than a cell holds, somewhere past the file's header.
        let link = |len: u64, page: u8| {
            let mut raw = [0; 9 + 30];
            raw[0] = 9;
            raw[9..17].copy_from_slice(&len.to_le_bytes());
            raw[17] = page;
            read(&raw)
        };
        assert_eq!(link(1025, 1), Ok(()));
        assert_eq!(link(1024, 1), Err(Malformed::Reserved));
        assert_eq!(link(1025, 0), Err(Malformed::Reserved));
        // A plant names a tree with a root and no commit, in whole extents of a page or more past the header's.
        let plant = |entry: &dyn Fn(&mut [u8]), extents: &[u8]| {
            let mut raw = [0; 9 + 66 + 4 + Extents::BYTES];
            raw[..9].copy_from_slice(&[11, 0, 0, 0, 0, 66, 0, 0, 0]);
            let fixed = &mut raw[9..9 + 66];
            fixed[0] = 9; // the root's page,
            fixed[26] = 1; // a key,
            fixed[65] = 1; // a level.
            entry(fixed);
            raw[75..79].copy_from_slice(&u32::try_from(extents.len()).expect("it is short").to_le_bytes());
            raw[79..79 + extents.len()].copy_from_slice(extents);
            let mut into = [0; 256];
            let len = part_holding(&mut into, &raw[..79 + extents.len()]);
            Record::read(&into[..len]).map(|_| ())
        };
        let nine = Extents::one(PageNumber::new(9).expect("a page"), 1);
        assert_eq!(plant(&|_| {}, &nine), Ok(()));
        assert_eq!(plant(&|fixed| fixed[..27].fill(0), &nine), Err(Malformed::Reserved), "no root");
        assert_eq!(plant(&|fixed| fixed[18] = 1, &nine), Err(Malformed::Reserved), "swapped");
        assert_eq!(plant(&|fixed| fixed[50] = 1, &nine), Err(Malformed::Reserved), "made");
        assert_eq!(plant(&|fixed| fixed[58] = 4, &nine), Err(Malformed::Reserved), "not an entry");
        assert_eq!(plant(&|_| {}, &[]), Err(Malformed::Reserved), "no extent");
        assert_eq!(plant(&|_| {}, &nine[1..]), Err(Malformed::Reserved), "part of one");
        let extent =
            |first: u64, pages: u64| plant(&|_| {}, &Extents::one(PageNumber::new(first).expect("a page"), pages));
        assert_eq!(extent(9, 0), Err(Malformed::Reserved), "of no pages");
        assert_eq!(extent(0, 1), Err(Malformed::Reserved), "the header's");
        assert_eq!(extent((1 << 48) - 1, 1), Ok(()));
        assert_eq!(extent((1 << 48) - 1, 2), Err(Malformed::Reserved), "past the last");
        // What an operation says it holds is within the record.
        assert_eq!(read(&[5, 1, 0, 0, 0]), Err(Malformed::OutOfPage));
        assert_eq!(read(&[5, 0, 0, 0]), Err(Malformed::OutOfPage));
        assert_eq!(read(&[5, 0xFF, 0xFF, 0xFF, 0xFF, 0]), Err(Malformed::OutOfPage));
        assert_eq!(read(&[8, 0, 0, 0, 0, 0, 0, 0]), Err(Malformed::OutOfPage));
        assert_eq!(read(&[4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]), Err(Malformed::OutOfPage));
        // A bound is none, with, or not with.
        assert_eq!(read(&[3, 0, 0, 0, 0, 0, 0]), Ok(()));
        assert_eq!(read(&[3, 0, 0, 0, 0, 3, 0]), Err(Malformed::Reserved));
        assert_eq!(read(&[3, 0, 0, 0, 0, 0, 3]), Err(Malformed::Reserved));
        let layout = |bytes: [u8; 7]| {
            let mut raw = [4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            raw[5..].copy_from_slice(&bytes);
            read(&raw)
        };
        assert_eq!(layout([3, 0, 0, 8, 0, 0, 16]), Ok(()));
        // Only two summaries are kept.
        assert_eq!(layout([4, 0, 0, 0, 0, 0, 0]), Err(Malformed::Reserved));
        assert_eq!(layout([0x80, 0, 0, 0, 0, 0, 0]), Err(Malformed::Reserved));
        // A summary not kept has no field.
        for at in 1..7 {
            let mut bytes = [0; 7];
            bytes[at] = 1;
            assert_eq!(layout(bytes), Err(Malformed::Reserved), "byte {at}");
        }
        // A field kept is of a width it may be.
        assert_eq!(layout([1, 0, 0, 0, 0, 0, 0]), Err(Malformed::Reserved));
        assert_eq!(layout([1, 0, 0, 9, 0, 0, 0]), Err(Malformed::Reserved));
        assert_eq!(layout([2, 0, 0, 0, 0, 0, 17]), Err(Malformed::Reserved));
    }
}
