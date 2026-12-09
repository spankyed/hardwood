//! Every on-disk layout, defined once.
//!
//! Bytes become meaning here and nowhere else. This crate sees `core` alone: it cannot allocate, and it is handed
//! bytes and hands back typed values, or a reason the bytes are not what they claim to be. No bytes make it
//! panic, and none make it read outside what it was given.
//!
//! Every number is stored least significant byte first. Every layout has its bytes written out in a test beside
//! it, so a change to an encoding is a change to those bytes, and comes with a change of [`VERSION`].
//!
//! - [`hash`]: BLAKE3 cut to 128 bits, and CRC32C.
//! - [`seq`]: a sequence number, which is also a page's stamp.
//! - [`mod@file`]: the data file's header.
//! - [`page`]: what every page begins with, and a page's number.
//! - [`leaf`]: keys in order and what is under each.
//! - [`head`]: where a value that has been appended to lies.
//! - [`catalog`]: what the tree of named trees holds of each tree.
//! - [`branch`]: separators in order, and the page each leads to with what is known of everything under it.
//! - [`journal`]: a segment's header, and the records the segments hold.
//! - [`space`]: what a commit says of the file's space, as a chain of pages each a change.

#![no_std]

pub mod branch;
pub mod catalog;
pub mod file;
pub mod hash;
pub mod head;
pub mod journal;
pub mod leaf;
pub mod page;
pub mod seq;
pub mod space;

/// The version of every layout here together. A file that says another is refused.
pub const VERSION: u32 = 7;

/// Why bytes are not what they were read as.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Malformed {
    /// There are fewer bytes than the layout has.
    TooShort {
        /// How many it needs.
        needs: usize,
        /// How many there are.
        has: usize,
    },
    /// The file does not begin as a data file of this kernel does.
    NotADataFile,
    /// The file's layouts are of a version this build does not have.
    UnknownVersion(u32),
    /// The page size is not a power of two from 4 KiB to 64 KiB.
    PageSize(u32),
    /// The checksum the bytes carry is not the checksum of the bytes.
    Checksum {
        /// What they carry.
        carried: u32,
        /// What they come to.
        computed: u32,
    },
    /// The page says it is of a kind there is not.
    PageKind(u8),
    /// A byte or a bit that is kept zero is not, or two things are said that cannot both be so.
    Reserved,
    /// The page is whole and is of another kind than the one it was read as.
    NotA(page::Kind),
    /// Something the page says lies within it does not.
    OutOfPage,
    /// Something is longer than the layout lets it be.
    OverLimit,
    /// The file does not begin as a segment of the journal does.
    NotAJournal,
    /// The record says it is of a kind there is not.
    RecordKind(u8),
    /// An operation in a record says it is of a kind there is not.
    OpKind(u8),
}

/// A page's number: its place in the data file, in pages. It is 48 bits, which no file reaches.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct PageNumber(u64);

impl PageNumber {
    /// How many bytes one is stored in.
    pub const BYTES: usize = 6;

    /// The page with `number` pages before it, or `None` if that is past 48 bits.
    #[must_use]
    pub const fn new(number: u64) -> Option<PageNumber> {
        if number < 1 << 48 { Some(PageNumber(number)) } else { None }
    }

    /// How many pages are before it.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// As it is stored.
    #[must_use]
    pub const fn to_bytes(self) -> [u8; PageNumber::BYTES] {
        let all = self.0.to_le_bytes();
        [all[0], all[1], all[2], all[3], all[4], all[5]]
    }

    /// As it was stored. Every six bytes are one.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; PageNumber::BYTES]) -> PageNumber {
        PageNumber(u64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], 0, 0]))
    }
}

impl core::fmt::Display for Malformed {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Malformed::TooShort { needs, has } => write!(f, "{has} bytes where the layout has {needs}"),
            Malformed::NotADataFile => write!(f, "not a data file"),
            Malformed::UnknownVersion(version) => write!(f, "format version {version}, and this build has {VERSION}"),
            Malformed::PageSize(size) => write!(f, "a page size of {size}"),
            Malformed::Checksum { carried, computed } => {
                write!(f, "a checksum of {carried:08x} over bytes that come to {computed:08x}")
            }
            Malformed::PageKind(kind) => write!(f, "a page of kind {kind}"),
            Malformed::Reserved => write!(f, "a byte that is kept zero is not"),
            Malformed::NotA(kind) => write!(f, "not a {kind:?}"),
            Malformed::OutOfPage => write!(f, "something the page says lies within it does not"),
            Malformed::OverLimit => write!(f, "something is longer than the layout lets it be"),
            Malformed::NotAJournal => write!(f, "not a segment of a journal"),
            Malformed::RecordKind(kind) => write!(f, "a record of kind {kind}"),
            Malformed::OpKind(kind) => write!(f, "an operation of kind {kind}"),
        }
    }
}

impl core::error::Error for Malformed {}

/// The first `N` bytes of `bytes`, or how short it is.
fn first<const N: usize>(bytes: &[u8]) -> Result<&[u8; N], Malformed> {
    bytes.first_chunk::<N>().ok_or(Malformed::TooShort { needs: N, has: bytes.len() })
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    (u64::from(u32_at(bytes, at + 4)) << 32) | u64::from(u32_at(bytes, at))
}
