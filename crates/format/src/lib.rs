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
//! - [`page`]: what every page begins with.

#![no_std]

pub mod file;
pub mod hash;
pub mod page;
pub mod seq;

/// The version of every layout here together. A file that says another is refused.
pub const VERSION: u32 = 1;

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
    /// A byte that is kept zero is not.
    Reserved,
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
        }
    }
}

impl core::error::Error for Malformed {}

/// The first `N` bytes of `bytes`, or how short it is.
fn first<const N: usize>(bytes: &[u8]) -> Result<&[u8; N], Malformed> {
    bytes.first_chunk::<N>().ok_or(Malformed::TooShort { needs: N, has: bytes.len() })
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    (u64::from(u32_at(bytes, at + 4)) << 32) | u64::from(u32_at(bytes, at))
}
