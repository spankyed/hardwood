//! Every on-disk layout, as bytes written by hand.
//!
//! `hardwood-format` has its own bytes beside each encoder, written by the encoder's author with the checksums
//! taken from what the code gave. Those catch a change. These are the other half: each layout written out byte
//! by byte from its description, by someone who did not write the encoder, with the checksum from a CRC written
//! here bit by bit from the polynomial. What the description says and what the code does are then two things
//! that were made apart and are held together: the bytes read back as the values they were written from, and the
//! encoder given those values writes these bytes.
//!
//! A byte changed here without the format's version changing is a format that has drifted.

use hardwood_format::branch::{self, Branch, Child};
use hardwood_format::catalog::{self, Field, Layout};
use hardwood_format::file;
use hardwood_format::leaf::{self, Cell, Leaf, Part, Spill};
use hardwood_format::page::Kind;
use hardwood_format::seq::Seq;
use hardwood_format::{PageNumber, VERSION};

/// CRC32C, a bit at a time: the Castagnoli polynomial reflected, all ones going in, the result inverted.
fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0x82F6_3B78 } else { crc >> 1 };
        }
    }
    !crc
}

#[test]
fn the_crc_written_here_is_the_published_one() {
    // RFC 3720, appendix B.4.
    assert_eq!(crc32c(&[0; 32]), 0x8A91_36AA);
    assert_eq!(crc32c(&[0xFF; 32]), 0x62A8_AB43);
    assert_eq!(crc32c(&(0..32).collect::<Vec<u8>>()), 0x46DD_794E);
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
}

const PAGE: usize = 4096;

/// Put `bytes` into `page` at `at`.
fn put(page: &mut [u8], at: usize, bytes: &[u8]) {
    page[at..at + bytes.len()].copy_from_slice(bytes);
}

/// Give a page its checksum: CRC32C of the whole page with the four bytes that carry it taken as zero, least
/// significant byte first, at bytes 4 to 8.
fn seal(page: &mut [u8]) {
    put(page, 4, &[0; 4]);
    let sum = crc32c(page);
    put(page, 4, &sum.to_le_bytes());
}

fn page_number(number: u64) -> PageNumber {
    PageNumber::new(number).expect("a page number of 48 bits")
}

// holds: format.golden
#[test]
fn the_bytes_of_the_data_file_s_header() {
    assert_eq!(VERSION, 1, "these bytes are of version 1: a change of format changes them and the version");
    let mut bytes = [0_u8; 36];
    put(&mut bytes, 0, b"hardwood");
    put(&mut bytes, 8, &[1, 0, 0, 0]); // version 1
    put(&mut bytes, 12, &[0x00, 0x10, 0x00, 0x00]); // pages of 4096 bytes
    let database: [u8; 16] =
        [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF];
    put(&mut bytes, 16, &database);
    let sum = crc32c(&bytes[..32]);
    put(&mut bytes, 32, &sum.to_le_bytes());

    let header = file::Header::from_bytes(&bytes).expect("it is a header");
    assert_eq!((header.page_size(), header.database()), (4096, database));
    assert_eq!(file::Header::new(4096, database).expect("a page size").to_bytes(), bytes);
}

/// A leaf of three cells under the prefix `key/`, written by the ninth commit of the second epoch.
fn a_leaf() -> Vec<u8> {
    let mut page = vec![0_u8; PAGE];
    put(&mut page, 0, &[1, 0]); // a leaf; a byte kept zero
    put(&mut page, 2, &[3, 0]); // three cells
    put(&mut page, 8, &[9, 0, 0, 0, 2, 0, 0, 0]); // its stamp: place 9 of epoch 2
    put(&mut page, 16, &[4, 0]); // a prefix of four bytes
    put(&mut page, 18, b"key/");
    // A slot for each cell, in the order of their keys: where the cell begins.
    put(&mut page, 22, &[0xF7, 0x0F]); // 4087
    put(&mut page, 24, &[0xD3, 0x0F]); // 4051
    put(&mut page, 26, &[0xAF, 0x0D]); // 3503

    // `key/a` with `one` under it: nine bytes, the last of the page.
    put(&mut page, 4087, &[0x00, 1, 0, 3, 0]); // nothing elsewhere; one byte of key; three of value
    put(&mut page, 4092, b"a");
    put(&mut page, 4093, b"one");

    // `key/b` with a value of 5,000 bytes, which is elsewhere: thirty-six bytes below the first.
    put(&mut page, 4051, &[0x02, 1, 0, 0, 0]); // the value is elsewhere; one byte of key; none of value here
    put(&mut page, 4056, b"b");
    put(&mut page, 4057, &[0x88, 0x13, 0, 0, 0, 0, 0, 0]); // 5,000 bytes
    put(&mut page, 4065, &[7, 0, 0, 0, 0, 0]); // from page 7
    put(&mut page, 4071, &[0x11; 16]); // which hash to this

    // `key/` and 512 of `c` and ten bytes more, which are elsewhere, with `v` under it.
    put(&mut page, 3503, &[0x01, 0x00, 0x02, 1, 0]); // the key goes on elsewhere; 512 of it here; one of value
    put(&mut page, 3508, &[b'c'; 512]);
    put(&mut page, 4020, &[10, 0, 0, 0, 0, 0, 0, 0]); // ten bytes more
    put(&mut page, 4028, &[9, 0, 0, 0, 0, 0]); // in page 9
    put(&mut page, 4034, &[0x22; 16]);
    put(&mut page, 4050, b"v");
    seal(&mut page);
    page
}

// holds: format.golden
#[test]
fn the_bytes_of_a_leaf() {
    let page = a_leaf();
    let long = [b'c'; 512];
    let cells = [
        Cell { key: Part::whole(b"a"), value: Part::whole(b"one") },
        Cell {
            key: Part::whole(b"b"),
            value: Part { here: &[], rest: Some(Spill { len: 5000, page: page_number(7), hash: [0x11; 16] }) },
        },
        Cell {
            key: Part { here: &long, rest: Some(Spill { len: 10, page: page_number(9), hash: [0x22; 16] }) },
            value: Part::whole(b"v"),
        },
    ];

    let leaf = Leaf::whole(&page).expect("it is a leaf, whole");
    assert_eq!((leaf.header().kind, leaf.header().entries, leaf.header().stamp), (Kind::Leaf, 3, Seq::new(2, 9)));
    assert_eq!(leaf.prefix(), b"key/");
    let read: Vec<Cell<'_>> = leaf.cells().map(|cell| cell.expect("a cell")).collect();
    assert_eq!(read, cells);

    let mut written = vec![0xEE_u8; PAGE];
    let mut writer = leaf::Writer::new(&mut written, Seq::new(2, 9), b"key/").expect("a page takes a leaf");
    for cell in &cells {
        writer.push(cell).expect("the cell fits");
    }
    writer.finish();
    assert_eq!(written, page);
}

/// A branch of two entries whose tree keeps a sum, with no prefix, written by the ninth commit of the second
/// epoch.
fn a_branch() -> Vec<u8> {
    let mut page = vec![0_u8; PAGE];
    put(&mut page, 0, &[2, 0]); // a branch; a byte kept zero
    put(&mut page, 2, &[2, 0]); // two entries
    put(&mut page, 8, &[9, 0, 0, 0, 2, 0, 0, 0]); // place 9 of epoch 2
    put(&mut page, 16, &[0, 0]); // no prefix
    put(&mut page, 18, &[16, 0]); // sixteen bytes of summary an entry; a byte kept zero
    put(&mut page, 20, &[0xBB, 0x0F]); // the first entry begins at 4027
    put(&mut page, 22, &[0x75, 0x0F]); // the second at 3957

    // The fence: a separator of no bytes, and page 3 under it. Sixty-nine bytes, the last of the page.
    put(&mut page, 4027, &[0x00, 0, 0]); // nothing elsewhere; no bytes of separator
    put(&mut page, 4030, &[3, 0, 0, 0, 0, 0]); // the child's page
    put(&mut page, 4036, &[0xDD, 0xCC, 0xBB, 0xAA]); // the checksum that page carries
    put(&mut page, 4040, &[5, 0, 0, 0, 2, 0, 0, 0]); // its stamp: place 5 of epoch 2
    put(&mut page, 4048, &[4, 0, 0, 0, 2, 0, 0, 0]); // the interval stamp: place 4 of epoch 2
    put(&mut page, 4056, &[7, 0, 0, 0, 0, 0, 0, 0]); // seven keys under it
    put(&mut page, 4064, &[0x33; 16]); // their content hash
    put(&mut page, 4080, &[0xE8, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // a sum of 1,000

    // The separator `m`, and page 4 under it: seventy bytes below the first.
    put(&mut page, 3957, &[0x00, 1, 0]);
    put(&mut page, 3960, b"m");
    put(&mut page, 3961, &[4, 0, 0, 0, 0, 0]);
    put(&mut page, 3967, &[0x04, 0x03, 0x02, 0x01]);
    put(&mut page, 3971, &[9, 0, 0, 0, 2, 0, 0, 0]); // place 9 of epoch 2
    put(&mut page, 3979, &[1, 0, 0, 0, 1, 0, 0, 0]); // place 1 of epoch 1
    put(&mut page, 3987, &[0x2C, 0x01, 0, 0, 0, 0, 0, 0]); // three hundred keys
    put(&mut page, 3995, &[0x44; 16]);
    put(&mut page, 4011, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]); // a sum of 2^64
    seal(&mut page);
    page
}

// holds: format.golden
#[test]
fn the_bytes_of_a_branch() {
    let page = a_branch();
    let (first, second) = (1000_u128.to_le_bytes(), (1_u128 << 64).to_le_bytes());
    let entries = [
        branch::Entry {
            key: Part::whole(b""),
            child: Child {
                page: page_number(3),
                checksum: 0xAABB_CCDD,
                stamp: Seq::new(2, 5),
                interval: Seq::new(2, 4),
                count: 7,
                hash: [0x33; 16],
            },
            summary: &first,
        },
        branch::Entry {
            key: Part::whole(b"m"),
            child: Child {
                page: page_number(4),
                checksum: 0x0102_0304,
                stamp: Seq::new(2, 9),
                interval: Seq::new(1, 1),
                count: 300,
                hash: [0x44; 16],
            },
            summary: &second,
        },
    ];

    let branch = Branch::whole(&page).expect("it is a branch, whole");
    assert_eq!(
        (branch.header().kind, branch.header().entries, branch.header().stamp),
        (Kind::Branch, 2, Seq::new(2, 9))
    );
    assert_eq!((branch.prefix(), branch.summary()), (&b""[..], 16));
    let read: Vec<branch::Entry<'_>> = branch.entries().map(|entry| entry.expect("an entry")).collect();
    assert_eq!(read, entries);

    let mut written = vec![0xEE_u8; PAGE];
    let mut writer = branch::Writer::new(&mut written, Seq::new(2, 9), b"", 16).expect("a page takes a branch");
    for entry in &entries {
        writer.push(entry).expect("the entry fits");
    }
    writer.finish();
    assert_eq!(written, page);
}

// holds: format.golden
#[test]
fn the_bytes_of_a_catalog_entry() {
    let mut bytes = [0_u8; 82];
    put(&mut bytes, 0, &[5, 0, 0, 0, 0, 0]); // the root is page 5
    put(&mut bytes, 6, &[0xEF, 0xBE, 0xAD, 0xDE]); // the checksum it carries
    put(&mut bytes, 10, &[9, 0, 0, 0, 2, 0, 0, 0]); // its stamp: place 9 of epoch 2
    put(&mut bytes, 18, &[3, 0, 0, 0, 2, 0, 0, 0]); // the root last put in place whole at place 3 of epoch 2
    put(&mut bytes, 26, &[0x10, 0x27, 0, 0, 0, 0, 0, 0]); // ten thousand keys
    put(&mut bytes, 34, &[0x55; 16]); // their content hash
    put(&mut bytes, 50, &[1, 0, 0, 0, 1, 0, 0, 0]); // made at place 1 of epoch 1
    put(&mut bytes, 58, &[0x01]); // it keeps a sum, and no least and greatest
    put(&mut bytes, 59, &[2, 0, 4]); // of the four bytes that begin two bytes into a value
    put(&mut bytes, 62, &[0, 0, 0]); // no field for a least and greatest
    put(&mut bytes, 65, &[3]); // three levels
    put(&mut bytes, 66, &[0x40, 0x42, 0x0F, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // a sum of a million

    let sum = 1_000_000_u128.to_le_bytes();
    let entry = catalog::Entry {
        root: Some((page_number(5), 0xDEAD_BEEF, Seq::new(2, 9))),
        swapped: Seq::new(2, 3),
        height: 3,
        count: 10_000,
        hash: [0x55; 16],
        created: Seq::new(1, 1),
        layout: Layout { sum: Some(Field { at: 2, width: 4 }), least_and_greatest: None },
        summary: &sum,
    };
    assert_eq!(catalog::Entry::read(&bytes), Ok(entry));
    let mut written = [0xEE_u8; 82];
    assert_eq!(entry.write(&mut written), Ok(82));
    assert_eq!(written, bytes);

    // A tree that holds nothing: sixty-six bytes, all zero but when it was made.
    let mut empty = [0_u8; 66];
    put(&mut empty, 50, &[1, 0, 0, 0, 1, 0, 0, 0]);
    let none = catalog::Entry {
        root: None,
        swapped: Seq::NONE,
        height: 0,
        count: 0,
        hash: [0; 16],
        created: Seq::new(1, 1),
        layout: Layout::default(),
        summary: &[],
    };
    assert_eq!(catalog::Entry::read(&empty), Ok(none));
    let mut written = [0xEE_u8; 66];
    assert_eq!(none.write(&mut written), Ok(66));
    assert_eq!(written, empty);
}
