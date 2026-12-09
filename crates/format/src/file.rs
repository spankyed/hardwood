//! The data file's header.
//!
//! It is written once, when the file is made, and is the file's first bytes. It says that this is a data file,
//! which version its layouts are of, and how large a page is, and it holds nothing that says where the database
//! is: that is the journal's. The rest of the first page is zero, and pages are numbered from that one, so page 0
//! is never a tree's.
//!
//! It also says which database the file is of. Nothing else ties a data file to its journal but lying beside it,
//! so a file restored beside a newer journal, or two databases' files crossed by a move, would be read as one
//! database until a checksum happened to object. The identity is sixteen bytes the system draws once, when the
//! file is made, and every journal segment and the lock file carry it too: an open refuses files that disagree.
//!
//! It says too whether the system it was made by syncs. One made by a system whose sync returns without writing,
//! design.md's `test_no_sync`, begins `hardtest` where any other begins `hardwood`: what is committed to it is
//! durable against a process's death and not a loss of power, and an open by a system that syncs refuses it, as one
//! that does not refuses a file made to sync. Nothing else of the file is other, and a build that knows no stamp
//! refuses it as not a data file.
//!
//! | bytes | holds |
//! | --- | --- |
//! | 0..8 | `hardwood`, or `hardtest` for a file made by a system that does not sync |
//! | 8..12 | the format version |
//! | 12..16 | the page size |
//! | 16..32 | which database this is |
//! | 32..36 | CRC32C of bytes 0..32 |

use crate::hash::crc32c;
use crate::{Malformed, VERSION, first, u32_at};

/// What a data file begins with.
pub const MAGIC: [u8; 8] = *b"hardwood";

/// What a data file made by a system that does not sync begins with instead.
pub const TEST_NO_SYNC: [u8; 8] = *b"hardtest";

/// The data file's header.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Header {
    page_size: u32,
    database: Database,
    syncs: bool,
}

/// Which database a file is of: sixteen bytes drawn once, by the system, when the database is made.
pub type Database = [u8; 16];

impl Header {
    /// How many bytes it is.
    pub const BYTES: usize = 36;

    /// The page size a database has unless it is made with another.
    pub const PAGE: u32 = 4096;

    /// The header of a file of `database` whose pages are `page_size` bytes.
    ///
    /// # Errors
    ///
    /// [`Malformed::PageSize`] unless it is a power of two from 4 KiB to 64 KiB.
    pub fn new(page_size: u32, database: Database) -> Result<Header, Malformed> {
        if page_size.is_power_of_two() && (4096..=65536).contains(&page_size) {
            Ok(Header { page_size, database, syncs: true })
        } else {
            Err(Malformed::PageSize(page_size))
        }
    }

    /// How many bytes a page is.
    #[must_use]
    pub fn page_size(self) -> u32 {
        self.page_size
    }

    /// Which database the file is of.
    #[must_use]
    pub fn database(self) -> Database {
        self.database
    }

    /// Whether the system the file was made by syncs.
    #[must_use]
    pub fn syncs(self) -> bool {
        self.syncs
    }

    /// The same, of a file made by a system that syncs or one that does not.
    #[must_use]
    pub fn made_by(self, syncs: bool) -> Header {
        Header { syncs, ..self }
    }

    /// As it is stored.
    #[must_use]
    pub fn to_bytes(self) -> [u8; Header::BYTES] {
        let mut bytes = [0; Header::BYTES];
        bytes[..8].copy_from_slice(if self.syncs { &MAGIC } else { &TEST_NO_SYNC });
        bytes[8..12].copy_from_slice(&VERSION.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.page_size.to_le_bytes());
        bytes[16..32].copy_from_slice(&self.database);
        let checksum = crc32c(0, &bytes[..32]);
        bytes[32..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    /// The header a file's first bytes are.
    ///
    /// # Errors
    ///
    /// In this order: too few bytes, not a data file, a checksum that is not the bytes', a version this build
    /// does not have, a page size that is not one. A file of another version is told from one that is damaged,
    /// since its header is whole.
    pub fn from_bytes(bytes: &[u8]) -> Result<Header, Malformed> {
        let bytes = first::<{ Header::BYTES }>(bytes)?;
        let syncs = match &bytes[..8] {
            magic if *magic == MAGIC => true,
            magic if *magic == TEST_NO_SYNC => false,
            _ => return Err(Malformed::NotADataFile),
        };
        let (carried, computed) = (u32_at(bytes, 32), crc32c(0, &bytes[..32]));
        if carried != computed {
            return Err(Malformed::Checksum { carried, computed });
        }
        match u32_at(bytes, 8) {
            VERSION => {
                let mut database = [0; 16];
                database.copy_from_slice(&bytes[16..32]);
                Header::new(u32_at(bytes, 12), database).map(|header| header.made_by(syncs))
            }
            other => Err(Malformed::UnknownVersion(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Database, Header};
    use crate::Malformed;
    use crate::hash::crc32c;

    const WHICH: Database =
        [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF];

    /// The header of a file of 4 KiB pages, byte for byte.
    const GOLDEN: [u8; 36] = [
        b'h', b'a', b'r', b'd', b'w', b'o', b'o', b'd', // what a data file begins with
        7, 0, 0, 0, // version 7
        0, 0x10, 0, 0, // pages of 4096 bytes
        0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, // which database,
        0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF, // sixteen bytes of it
        0x01, 0xCE, 0xB9, 0xE6, // CRC32C of the thirty-two bytes before
    ];

    #[test]
    fn the_bytes_of_a_header() {
        let header = Header::new(Header::PAGE, WHICH).expect("4 KiB is a page size");
        assert_eq!(header.to_bytes(), GOLDEN);
        assert_eq!(Header::from_bytes(&GOLDEN), Ok(header));
        assert_eq!((header.page_size(), header.database()), (4096, WHICH));
        // More bytes after it are the rest of the page, and not its concern.
        let mut page = [0; 64];
        page[..36].copy_from_slice(&GOLDEN);
        assert_eq!(Header::from_bytes(&page), Ok(header));
    }

    /// The same file made by a system that does not sync: its first eight bytes and its checksum are other.
    #[test]
    fn the_bytes_of_a_header_of_a_file_made_by_a_system_that_does_not_sync() {
        let mut golden = GOLDEN;
        golden[..8].copy_from_slice(b"hardtest");
        golden[32..].copy_from_slice(&[0x9B, 0xC7, 0xBC, 0xA4]);
        let header = Header::new(Header::PAGE, WHICH).expect("4 KiB is a page size").made_by(false);
        assert_eq!(header.to_bytes(), golden);
        assert_eq!(Header::from_bytes(&golden), Ok(header));
        assert_eq!((header.syncs(), header.page_size(), header.database()), (false, 4096, WHICH));
        assert_eq!(Header::from_bytes(&GOLDEN).map(Header::syncs), Ok(true));
        assert_eq!(header.made_by(true).to_bytes(), GOLDEN);
    }

    #[test]
    fn a_page_size_is_a_power_of_two_from_four_to_sixty_four_kib() {
        for size in [4096, 8192, 16384, 32768, 65536] {
            assert_eq!(Header::new(size, WHICH).map(Header::page_size), Ok(size));
        }
        for size in [0, 1, 2048, 4095, 4097, 6144, 131_072, u32::MAX] {
            assert_eq!(Header::new(size, WHICH), Err(Malformed::PageSize(size)));
        }
    }

    /// With its checksum made right again, so that each is refused for what it is.
    fn sealed(mut bytes: [u8; 36]) -> [u8; 36] {
        let checksum = crc32c(0, &bytes[..32]);
        bytes[32..].copy_from_slice(&checksum.to_le_bytes());
        bytes
    }

    #[test]
    fn what_is_not_a_header_is_refused_for_what_it_is() {
        assert_eq!(Header::from_bytes(&GOLDEN[..35]), Err(Malformed::TooShort { needs: 36, has: 35 }));
        assert_eq!(Header::from_bytes(&[]), Err(Malformed::TooShort { needs: 36, has: 0 }));
        let mut other = GOLDEN;
        other[0] = b'H';
        assert_eq!(Header::from_bytes(&other), Err(Malformed::NotADataFile));
        for other in [0, 1, 2, 3, 4, 5, 6, 8] {
            let mut version = GOLDEN;
            version[8] = other;
            assert_eq!(Header::from_bytes(&sealed(version)), Err(Malformed::UnknownVersion(u32::from(other))));
        }
        let mut odd = GOLDEN;
        odd[13] = 0x18;
        assert_eq!(Header::from_bytes(&sealed(odd)), Err(Malformed::PageSize(6144)));
    }

    /// Any one bit of the bytes it covers or of the checksum itself.
    #[test]
    fn a_header_with_a_bit_changed_is_refused() {
        for bit in 0..GOLDEN.len() * 8 {
            let mut bytes = GOLDEN;
            bytes[bit / 8] ^= 1 << (bit % 8);
            assert!(Header::from_bytes(&bytes).is_err(), "bit {bit}");
        }
    }
}
