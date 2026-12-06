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
    assert_eq!(VERSION, 7, "these bytes are of version 7: a change of format changes them and the version");
    let mut bytes = [0_u8; 36];
    put(&mut bytes, 0, b"hardwood");
    put(&mut bytes, 8, &[7, 0, 0, 0]); // version 7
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
            value: Part {
                here: &[],
                rest: Some(Spill { len: 5000, page: page_number(7), hash: [0x11; 16], head: false }),
            },
        },
        Cell {
            key: Part {
                here: &long,
                rest: Some(Spill { len: 10, page: page_number(9), hash: [0x22; 16], head: false }),
            },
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
    put(&mut page, 20, &[0xB5, 0x0F]); // the first entry begins at 4021
    put(&mut page, 22, &[0x69, 0x0F]); // the second at 3945

    // The fence: a separator of no bytes, and page 3 under it. Seventy-five bytes, the last of the page.
    put(&mut page, 4021, &[0x00, 0, 0]); // nothing elsewhere; no bytes of separator
    put(&mut page, 4024, &[3, 0, 0, 0, 0, 0]); // the child's page
    put(&mut page, 4030, &[0xDD, 0xCC, 0xBB, 0xAA]); // the checksum that page carries
    put(&mut page, 4034, &[5, 0, 0, 0, 2, 0, 0, 0]); // its stamp: place 5 of epoch 2
    put(&mut page, 4042, &[4, 0, 0, 0, 2, 0, 0, 0]); // the interval stamp: place 4 of epoch 2
    put(&mut page, 4050, &[7, 0, 0, 0, 0, 0, 0, 0]); // seven keys under it
    put(&mut page, 4058, &[0x33; 16]); // their content hash
    put(&mut page, 4074, &[6, 0, 0, 0, 0, 0]); // nothing under it past page 6
    put(&mut page, 4080, &[0xE8, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // a sum of 1,000

    // The separator `m`, and page 4 under it: seventy-six bytes below the first.
    put(&mut page, 3945, &[0x00, 1, 0]);
    put(&mut page, 3948, b"m");
    put(&mut page, 3949, &[4, 0, 0, 0, 0, 0]);
    put(&mut page, 3955, &[0x04, 0x03, 0x02, 0x01]);
    put(&mut page, 3959, &[9, 0, 0, 0, 2, 0, 0, 0]); // place 9 of epoch 2
    put(&mut page, 3967, &[1, 0, 0, 0, 1, 0, 0, 0]); // place 1 of epoch 1
    put(&mut page, 3975, &[0x2C, 0x01, 0, 0, 0, 0, 0, 0]); // three hundred keys
    put(&mut page, 3983, &[0x44; 16]);
    put(&mut page, 3999, &[4, 0, 0, 0, 0, 0]); // nothing under it past its own page
    put(&mut page, 4005, &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]); // a sum of 2^64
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
            reach: page_number(6),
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
            reach: page_number(4),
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
    let mut bytes = [0_u8; 88];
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
    put(&mut bytes, 66, &[0x10, 0, 0, 0, 0, 0]); // nothing of it past page 16
    put(&mut bytes, 72, &[0x40, 0x42, 0x0F, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // a sum of a million

    let sum = 1_000_000_u128.to_le_bytes();
    let entry = catalog::Entry {
        root: Some((page_number(5), 0xDEAD_BEEF, Seq::new(2, 9))),
        swapped: Seq::new(2, 3),
        height: 3,
        reach: page_number(16),
        count: 10_000,
        hash: [0x55; 16],
        created: Seq::new(1, 1),
        layout: Layout { sum: Some(Field { at: 2, width: 4 }), least_and_greatest: None },
        summary: &sum,
    };
    assert_eq!(catalog::Entry::read(&bytes), Ok(entry));
    let mut written = [0xEE_u8; 88];
    assert_eq!(entry.write(&mut written), Ok(88));
    assert_eq!(written, bytes);

    // A tree that holds nothing: seventy-two bytes, all zero but when it was made.
    let mut empty = [0_u8; 72];
    put(&mut empty, 50, &[1, 0, 0, 0, 1, 0, 0, 0]);
    let none = catalog::Entry {
        root: None,
        swapped: Seq::NONE,
        height: 0,
        reach: page_number(0),
        count: 0,
        hash: [0; 16],
        created: Seq::new(1, 1),
        layout: Layout::default(),
        summary: &[],
    };
    assert_eq!(catalog::Entry::read(&empty), Ok(none));
    let mut written = [0xEE_u8; 72];
    assert_eq!(none.write(&mut written), Ok(72));
    assert_eq!(written, empty);
}

// The journal: a segment's header and each kind of record, written byte by byte from the description in
// `hardwood_format::journal`, and held both ways as the page layouts above are.

mod journal {
    use core::ops::Bound;

    use hardwood_format::branch::Child;
    use hardwood_format::catalog::{self, Field, Layout};
    use hardwood_format::journal::{Extents, Kind, MAGIC, Op, Record, Segment, Writer};
    use hardwood_format::seq::Seq;

    use super::{crc32c, page_number, put};

    // holds: format.golden
    #[test]
    fn the_bytes_of_a_segments_header() {
        let mut bytes = [0_u8; 44];
        put(&mut bytes, 0, b"hwjournl");
        put(&mut bytes, 8, &[7, 0, 0, 0]); // version 7
        // 12..16 zero
        put(&mut bytes, 16, &[0x5A; 16]); // the database
        put(&mut bytes, 32, &[7, 0, 0, 0, 0, 0, 0, 0]); // segment 7
        let sum = crc32c(&bytes[..40]);
        put(&mut bytes, 40, &sum.to_le_bytes());
        assert_eq!(MAGIC, *b"hwjournl");
        let segment = Segment { database: [0x5A; 16], number: 7 };
        assert_eq!(Segment::from_bytes(&bytes), Ok(segment));
        assert_eq!(segment.to_bytes(), bytes);
    }

    /// A record's header: its length, its checksum with those four bytes as zero, its kind, three zero bytes,
    /// the epoch, the durable number carried and the chain hash of the record before.
    fn header(record: &mut [u8], kind: u8, epoch: u32, durable: [u8; 8], follows: [u8; 16]) {
        let len = record.len() as u32;
        put(record, 0, &len.to_le_bytes());
        record[8] = kind;
        put(record, 12, &epoch.to_le_bytes());
        put(record, 16, &durable);
        put(record, 24, &follows);
    }

    fn seal(record: &mut [u8]) {
        put(record, 4, &[0; 4]);
        let sum = crc32c(record);
        put(record, 4, &sum.to_le_bytes());
    }

    /// A byte string as an operation carries it: its length as four bytes, then it.
    fn string(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
    }

    /// Hold a record written by hand: read, it is what it was written from, with these operations; and written
    /// by the writer from those, it is these bytes.
    fn held(bytes: &[u8], kind: Kind, epoch: u32, durable: Seq, follows: [u8; 16], ops: &[Op<'_>]) {
        let record = Record::read(bytes).expect("a record written by hand from the description");
        assert_eq!((record.kind, record.epoch, record.durable, record.follows), (kind, epoch, durable, follows));
        assert_eq!(record.bytes(), bytes.len());
        assert_eq!(record.ops().collect::<Vec<_>>(), ops);
        let mut written = vec![0xEE_u8; bytes.len() + 64];
        let mut writer = Writer::new(&mut written, kind, epoch, durable, follows).expect("room");
        for op in ops {
            writer.push(op).expect("room for the operation");
        }
        let len = writer.finish();
        assert_eq!(&written[..len], bytes, "the writer writes other bytes than the description says");
    }

    // holds: format.golden
    #[test]
    fn the_bytes_of_a_commit_record_with_every_kind_of_operation() {
        let mut ops = Vec::new();
        ops.push(1); // put
        string(&mut ops, b"t");
        string(&mut ops, b"key");
        string(&mut ops, b"value");
        ops.push(2); // delete
        string(&mut ops, b"t");
        string(&mut ops, b"gone");
        ops.push(3); // delete a range: from "a" with it, to "m" without it
        string(&mut ops, b"t");
        ops.push(1);
        string(&mut ops, b"a");
        ops.push(2);
        string(&mut ops, b"m");
        ops.push(3); // and one with no bounds
        string(&mut ops, b"u");
        ops.extend_from_slice(&[0, 0]);
        ops.push(4); // make a tree that keeps a sum of the two bytes at 3, and the least and greatest of one at 0
        string(&mut ops, b"new");
        ops.extend_from_slice(&[0b11, 3, 0, 2, 0, 0, 1]);
        ops.push(5); // drop
        string(&mut ops, b"old");
        ops.push(6); // name again
        string(&mut ops, b"x");
        string(&mut ops, b"y");
        ops.push(7); // swap
        string(&mut ops, b"p");
        string(&mut ops, b"q");
        ops.push(8); // where epoch 3 ended: at place 41
        ops.extend_from_slice(&[3, 0, 0, 0, 41, 0, 0, 0]);
        ops.push(9); // link: under "big" in t, a value of 5,000 bytes from page 12, hashing to 0x7C times sixteen
        string(&mut ops, b"t");
        string(&mut ops, b"big");
        ops.extend_from_slice(&[0x88, 0x13, 0, 0, 0, 0, 0, 0]);
        ops.extend_from_slice(&[12, 0, 0, 0, 0, 0]);
        ops.extend_from_slice(&[0x7C; 16]);
        ops.push(10); // append
        string(&mut ops, b"t");
        string(&mut ops, b"log");
        string(&mut ops, b"more");
        ops.push(11); // plant: a tree "r" built aside, its catalog entry 72 bytes
        string(&mut ops, b"r");
        ops.extend_from_slice(&[72, 0, 0, 0]);
        ops.extend_from_slice(&[20, 0, 0, 0, 0, 0]); // its root at page 20,
        ops.extend_from_slice(&[0x44, 0x33, 0x22, 0x11]); // carrying this checksum,
        ops.extend_from_slice(&[9, 0, 0, 0, 4, 0, 0, 0]); // stamped place 9 of epoch 4;
        ops.extend_from_slice(&[0; 8]); // swapped by no commit,
        ops.extend_from_slice(&[0xE8, 0x03, 0, 0, 0, 0, 0, 0]); // 1,000 keys,
        ops.extend_from_slice(&[0x5E; 16]); // their hash,
        ops.extend_from_slice(&[0; 8]); // made by no commit,
        ops.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]); // no summaries,
        ops.push(2); // two levels,
        ops.extend_from_slice(&[49, 0, 0, 0, 0, 0]); // nothing of it past page 49;
        ops.extend_from_slice(&[28, 0, 0, 0]); // in two extents:
        ops.extend_from_slice(&[16, 0, 0, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0]); // five pages from page 16,
        ops.extend_from_slice(&[40, 0, 0, 0, 0, 0, 10, 0, 0, 0, 0, 0, 0, 0]); // ten from page 40
        ops.push(12); // the transaction maintains

        let mut record = vec![0_u8; 40 + 24 + ops.len()];
        header(&mut record, 2, 4, [9, 0, 0, 0, 4, 0, 0, 0], [0x11; 16]);
        put(&mut record, 40, &[10, 0, 0, 0, 4, 0, 0, 0]); // the commit: place 10 of epoch 4
        put(&mut record, 48, &[0x22; 16]); // its content hash
        put(&mut record, 64, &ops);
        seal(&mut record);

        let layout =
            Layout { sum: Some(Field { at: 3, width: 2 }), least_and_greatest: Some(Field { at: 0, width: 1 }) };
        let extents = [Extents::one(page_number(16), 5), Extents::one(page_number(40), 10)].concat();
        let ops = [
            Op::Put { tree: b"t", key: b"key", value: b"value" },
            Op::Delete { tree: b"t", key: b"gone" },
            Op::DeleteRange { tree: b"t", start: Bound::Included(b"a"), end: Bound::Excluded(b"m") },
            Op::DeleteRange { tree: b"u", start: Bound::Unbounded, end: Bound::Unbounded },
            Op::Create { tree: b"new", layout },
            Op::Drop { tree: b"old" },
            Op::Rename { from: b"x", to: b"y" },
            Op::Swap { one: b"p", other: b"q" },
            Op::Ended { epoch: 3, place: 41 },
            Op::Link {
                tree: b"t",
                key: b"big",
                value: super::Spill { len: 5_000, page: super::page_number(12), hash: [0x7C; 16], head: false },
            },
            Op::Append { tree: b"t", key: b"log", bytes: b"more" },
            Op::Plant {
                tree: b"r",
                root: catalog::Entry {
                    root: Some((page_number(20), 0x1122_3344, Seq::new(4, 9))),
                    swapped: Seq::NONE,
                    height: 2,
                    reach: page_number(49),
                    count: 1000,
                    hash: [0x5E; 16],
                    created: Seq::NONE,
                    layout: Layout::default(),
                    summary: &[],
                },
                extents: Extents::read(&extents).expect("they are extents"),
            },
            Op::Maintains,
        ];
        let kind = Kind::Commit { seq: Seq::new(4, 10), content: [0x22; 16] };
        held(&record, kind, 4, Seq::new(4, 9), [0x11; 16], &ops);
    }

    // holds: format.golden
    #[test]
    fn the_bytes_of_a_part_record() {
        let mut ops = vec![5];
        string(&mut ops, b"t");
        let mut record = vec![0_u8; 40 + ops.len()];
        header(&mut record, 1, 2, [0; 8], [0x33; 16]);
        put(&mut record, 40, &ops);
        seal(&mut record);
        held(&record, Kind::Part, 2, Seq::NONE, [0x33; 16], &[Op::Drop { tree: b"t" }]);
    }

    // holds: format.golden
    #[test]
    fn the_bytes_of_a_checkpoint_record_with_a_catalog_and_without() {
        let mut record = vec![0_u8; 40 + 114];
        header(&mut record, 3, 5, [7, 0, 0, 0, 5, 0, 0, 0], [0x44; 16]);
        put(&mut record, 40, &[6, 0, 0, 0, 5, 0, 0, 0]); // of commit 6 of epoch 5
        put(&mut record, 48, &[0x55; 16]); // its content hash
        record[64] = 1; // a catalog
        // Its root, as a branch entry has a child: page, checksum, stamp, interval, count, hash.
        put(&mut record, 65, &[12, 0, 0, 0, 0, 0]);
        put(&mut record, 71, &[0xDD, 0xCC, 0xBB, 0xAA]);
        put(&mut record, 75, &[6, 0, 0, 0, 5, 0, 0, 0]);
        put(&mut record, 83, &[2, 0, 0, 0, 5, 0, 0, 0]);
        put(&mut record, 91, &[3, 0, 0, 0, 0, 0, 0, 0]);
        put(&mut record, 99, &[0x66; 16]);
        record[115] = 2; // two levels
        put(&mut record, 146, &[2, 0, 0, 0, 5, 0, 0, 0]); // before it is the checkpoint of commit 2 of epoch 5
        seal(&mut record);
        let child = Child {
            page: page_number(12),
            checksum: 0xAABB_CCDD,
            stamp: Seq::new(5, 6),
            interval: Seq::new(5, 2),
            count: 3,
            hash: [0x66; 16],
        };
        // No space named: the 30 bytes after the levels are zero.
        let kind = Kind::Checkpoint {
            seq: Seq::new(5, 6),
            content: [0x55; 16],
            root: Some((child, 2)),
            space: None,
            before: Seq::new(5, 2),
        };
        held(&record, kind, 5, Seq::new(5, 7), [0x44; 16], &[]);

        // With no catalog, no space and none before it: the flag and the 89 bytes after it all zero.
        let mut empty = vec![0_u8; 40 + 114];
        header(&mut empty, 3, 1, [0; 8], [0; 16]);
        seal(&mut empty);
        let kind = Kind::Checkpoint { seq: Seq::NONE, content: [0; 16], root: None, space: None, before: Seq::NONE };
        held(&empty, kind, 1, Seq::NONE, [0; 16], &[]);
    }

    /// A checkpoint whose commit wrote its space: the 30 bytes after the levels name it as a value elsewhere is
    /// named, its length, its first page and its hash.
    // holds: format.golden
    #[test]
    fn the_bytes_of_a_checkpoint_record_that_names_its_space() {
        let mut record = vec![0_u8; 40 + 114];
        header(&mut record, 3, 2, [4, 0, 0, 0, 2, 0, 0, 0], [0x99; 16]);
        put(&mut record, 40, &[4, 0, 0, 0, 2, 0, 0, 0]); // of commit 4 of epoch 2
        put(&mut record, 48, &[0xAB; 16]);
        // No catalog: the flag and the 51 bytes after it zero. Then the space.
        put(&mut record, 116, &[0x00, 0x20, 0, 0, 0, 0, 0, 0]); // 8,192 bytes
        put(&mut record, 124, &[40, 0, 0, 0, 0, 0]); // from page 40
        put(&mut record, 130, &[0xCD; 16]); // which hash to this
        seal(&mut record);
        let space = hardwood_format::leaf::Spill { len: 8192, page: page_number(40), hash: [0xCD; 16], head: false };
        let kind = Kind::Checkpoint {
            seq: Seq::new(2, 4),
            content: [0xAB; 16],
            root: None,
            space: Some(space),
            before: Seq::NONE,
        };
        held(&record, kind, 2, Seq::new(2, 4), [0x99; 16], &[]);
    }

    // holds: format.golden
    #[test]
    fn the_bytes_of_an_epoch_record_and_a_seal() {
        let mut epoch = vec![0_u8; 56];
        header(&mut epoch, 4, 9, [3, 0, 0, 0, 8, 0, 0, 0], [0x77; 16]);
        put(&mut epoch, 40, &[1, 0, 0, 0, 8, 0, 0, 0]); // its session stands on the checkpoint of commit 1 of epoch 8
        put(&mut epoch, 48, &[7, 0, 0, 0, 6, 0, 0, 0]); // before which is that of commit 7 of epoch 6
        seal(&mut epoch);
        held(
            &epoch,
            Kind::Epoch { stands_on: Seq::new(8, 1), before: Seq::new(6, 7) },
            9,
            Seq::new(8, 3),
            [0x77; 16],
            &[],
        );

        let mut sealed = vec![0_u8; 48];
        header(&mut sealed, 5, 9, [0; 8], [0x88; 16]);
        put(&mut sealed, 40, &[8, 0, 0, 0, 0, 0, 0, 0]); // the journal goes on in segment 8
        seal(&mut sealed);
        held(&sealed, Kind::Seal { next: 8 }, 9, Seq::NONE, [0x88; 16], &[]);
    }

    /// A record written by hand with a byte changed reads as no record: the checksum, a byte kept zero, a kind
    /// there is not, a length past what it has.
    #[test]
    fn a_record_with_a_byte_changed_is_not_read() {
        let mut epoch = vec![0_u8; 56];
        header(&mut epoch, 4, 1, [0; 8], [0; 16]);
        seal(&mut epoch);
        assert!(Record::read(&epoch).is_ok());
        for at in 0..epoch.len() {
            let mut changed = epoch.clone();
            changed[at] ^= 0x10;
            assert!(Record::read(&changed).is_err(), "byte {at} changed, and the record still reads");
        }
        let mut zero_kept = epoch.clone();
        zero_kept[10] = 1;
        seal(&mut zero_kept);
        assert!(Record::read(&zero_kept).is_err(), "a byte kept zero that is not");
        let mut unknown = epoch.clone();
        unknown[8] = 9;
        seal(&mut unknown);
        assert!(Record::read(&unknown).is_err(), "a kind there is not");
    }
}
