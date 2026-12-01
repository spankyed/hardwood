//! Any bytes, given to everything that reads a file: `file.any-bytes-safe`.
//!
//! [`any_bytes`] is what the fuzz target in `fuzz/` calls with whatever the fuzzer makes, and what a check here
//! calls with bytes made from a seed, so that it is run on every push and not only where a fuzzer is. It is safe
//! code over the format's readers and the kernel's store. What it holds:
//!
//! - nothing panics, whatever the bytes are;
//! - what a reader hands back lies within the bytes it was given: no key, value, prefix or summary is longer
//!   than the page, and a page has no more cells than it says;
//! - a page a reader believes whole is one the writer writes: given the cells or entries the reader found, the
//!   writer refuses none of them as not a cell, and what it writes reads back as the same;
//! - a header or a catalog entry that is read writes back as the bytes it was read from;
//! - a store opened over the bytes answers for every page with the page or with an error; and all it asks of
//!   the system is bytes that the file has: none past its end, and nothing written.
//!
//! "No allocation the file's size does not bound" is the fuzzer's to hold, with a limit on any one allocation
//! (`-malloc_limit_mb`): nothing here takes memory by a length that a page states.
//!
//! **Bytes that get past a checksum.** A page of bytes drawn at random is turned away at its checksum and
//! nothing behind that is run. So the first byte says what is made of the rest: a page as it is; or a leaf or a
//! branch that is well made, changed at the places the bytes say and, on a bit of that first byte, given the
//! checksum of what it then is; or a file of such pages under a header, changed the same way.

use hardwood_format::branch::{self, Branch, Child};
use hardwood_format::leaf::{self, Cell, Leaf, Part, Spill};
use hardwood_format::seq::Seq;
use hardwood_format::{PageNumber, catalog, file, page};
use hardwood_kernel::store::{Kept, Store};
use hardwood_kernel::system::File;
use hardwood_sim::{Asked, Sim};

/// The size of the pages that are made here. A page given as it is has whatever length it has.
const PAGE: usize = 4096;

fn page_number(number: u64) -> PageNumber {
    PageNumber::new(number).expect("a page number of 48 bits")
}

/// A leaf that is well made: a prefix, a short cell, a cell whose value is elsewhere, a cell whose key goes on
/// elsewhere, and cells enough that changes land in them.
fn a_leaf() -> Vec<u8> {
    let mut page = vec![0; PAGE];
    let long = [b'c'; PAGE / 8];
    let mut writer = leaf::Writer::new(&mut page, Seq::new(2, 9), b"key/").expect("a page takes a leaf");
    let spill = |len, page, fill| Spill { len, page: page_number(page), hash: [fill; 16] };
    let mut cells = vec![
        Cell { key: Part::whole(b"a"), value: Part::whole(b"one") },
        Cell { key: Part::whole(b"b"), value: Part { here: &[], rest: Some(spill(5000, 2, 0x11)) } },
        Cell { key: Part { here: &long, rest: Some(spill(10, 3, 0x22)) }, value: Part::whole(b"v") },
    ];
    let keys: Vec<[u8; 2]> = (0..40_u8).map(|nth| [b'd', nth]).collect();
    cells.extend(
        keys.iter().map(|key| Cell { key: Part::whole(key), value: Part::whole(&long[..usize::from(key[1])]) }),
    );
    for cell in &cells {
        writer.push(cell).expect("the cell fits");
    }
    writer.finish();
    page
}

/// A branch that is well made, of a tree that keeps a sum.
fn a_branch() -> Vec<u8> {
    let mut page = vec![0; PAGE];
    let mut writer = branch::Writer::new(&mut page, Seq::new(2, 9), b"key/", 16).expect("a page takes a branch");
    let keys: Vec<Vec<u8>> =
        (0..30_u8).map(|nth| if nth == 0 { Vec::new() } else { vec![b'a' + nth; usize::from(nth)] }).collect();
    for (nth, key) in keys.iter().enumerate() {
        let child = Child {
            page: page_number(1 + nth as u64 % 3),
            checksum: 0xAABB_CC00 + nth as u32,
            stamp: Seq::new(2, 5),
            interval: Seq::new(2, 4),
            count: 7 + nth as u64,
            hash: [0x33; 16],
        };
        let summary = (1000 * nth as u128).to_le_bytes();
        writer.push(&branch::Entry { key: Part::whole(key), child, summary: &summary }).expect("the entry fits");
    }
    writer.finish();
    page
}

/// Change `bytes` at the places `edits` says: each three bytes of it are a place, two bytes, and what to put
/// there.
fn edit(bytes: &mut [u8], edits: &[u8]) {
    for edit in edits.as_chunks::<3>().0 {
        let at = usize::from(u16::from_le_bytes([edit[0], edit[1]])) % bytes.len();
        bytes[at] = edit[2];
    }
}

/// What a part of a key or a value has here, held to the page it is from.
fn within(part: &Part<'_>, page: &[u8]) {
    assert!(part.here.len() <= page.len(), "a part of {} bytes from a page of {}", part.here.len(), page.len());
}

fn a_leaf_read(page: &[u8]) {
    let Ok(leaf) = Leaf::open(page) else {
        assert!(Leaf::whole(page).is_err(), "a leaf that does not open is whole");
        return;
    };
    assert!(leaf.prefix().len() <= page.len() && leaf.len() <= page.len() / 2);
    assert_eq!(leaf.cells().count(), leaf.len());
    let _ = (leaf.header(), leaf.is_empty());
    for nth in 0..leaf.len() + 2 {
        if let Ok(cell) = leaf.cell(nth) {
            assert!(nth < leaf.len(), "a cell past the last");
            within(&cell.key, page);
            within(&cell.value, page);
            assert!(cell.bytes() <= page.len());
        }
    }
    let Ok(whole) = Leaf::whole(page) else { return };
    // A leaf believed whole is one the writer writes.
    let cells: Vec<Cell<'_>> = whole.cells().map(|cell| cell.expect("every cell of a whole leaf is one")).collect();
    let mut again = vec![0; page.len()];
    let Ok(mut writer) = leaf::Writer::new(&mut again, whole.header().stamp, whole.prefix()) else {
        panic!("a whole leaf has a prefix the writer does not take");
    };
    for cell in &cells {
        match writer.push(cell) {
            Ok(()) => {}
            // Two slots can say one cell, and then the page holds more cells than it has room to write apart.
            Err(leaf::Refused::Full) => return,
            Err(refused) => panic!("a whole leaf has a cell the writer does not take: {refused:?}"),
        }
    }
    writer.finish();
    let reread = Leaf::whole(&again).expect("what the writer wrote is whole");
    assert_eq!(reread.prefix(), whole.prefix());
    assert!(reread.cells().map(|cell| cell.expect("a cell")).eq(cells), "a leaf written again reads differently");
}

fn a_branch_read(page: &[u8]) {
    let Ok(branch) = Branch::open(page) else {
        assert!(Branch::whole(page).is_err(), "a branch that does not open is whole");
        return;
    };
    assert!(branch.prefix().len() <= page.len() && branch.len() <= page.len() / 2 && branch.summary() <= 255);
    assert_eq!(branch.entries().count(), branch.len());
    let _ = (branch.header(), branch.is_empty());
    for nth in 0..branch.len() + 2 {
        if let Ok(entry) = branch.entry(nth) {
            assert!(nth < branch.len(), "an entry past the last");
            within(&entry.key, page);
            assert!(entry.summary.len() == branch.summary() && entry.bytes() <= page.len());
        }
    }
    let Ok(whole) = Branch::whole(page) else { return };
    let entries: Vec<branch::Entry<'_>> =
        whole.entries().map(|entry| entry.expect("every entry of a whole branch is one")).collect();
    let mut again = vec![0; page.len()];
    let summary = u8::try_from(whole.summary()).expect("a width of a byte");
    let Ok(mut writer) = branch::Writer::new(&mut again, whole.header().stamp, whole.prefix(), summary) else {
        panic!("a whole branch has a prefix the writer does not take");
    };
    for entry in &entries {
        match writer.push(entry) {
            Ok(()) => {}
            Err(branch::Refused::Full) => return,
            Err(refused) => panic!("a whole branch has an entry the writer does not take: {refused:?}"),
        }
    }
    writer.finish();
    let reread = Branch::whole(&again).expect("what the writer wrote is whole");
    assert_eq!(reread.prefix(), whole.prefix());
    assert!(
        reread.entries().map(|entry| entry.expect("an entry")).eq(entries),
        "a branch written again reads differently"
    );
}

/// Give `bytes` to every reader of the format as a page, as a header and as a catalog entry.
fn read(bytes: &[u8]) {
    if let Ok(header) = file::Header::from_bytes(bytes) {
        assert_eq!(
            header.to_bytes()[..],
            bytes[..file::Header::BYTES],
            "a header that is read writes back differently"
        );
    }
    let _ = (page::Header::read(bytes), page::checksum(bytes));
    if let Ok(header) = page::check(bytes) {
        assert_eq!(Ok(header), page::Header::read(bytes));
    }
    a_leaf_read(bytes);
    a_branch_read(bytes);
    // A catalog entry is a value in a leaf, of any length: every start of the bytes, up to what one can be.
    for len in 0..=bytes.len().min(160) {
        let from = &bytes[..len];
        let Ok(entry) = catalog::Entry::read(from) else { continue };
        assert!(entry.bytes() == len && entry.summary.len() <= len);
        let mut again = vec![0xEE; len];
        assert_eq!(entry.write(&mut again), Ok(len));
        assert_eq!(again, from, "a catalog entry that is read writes back differently");
    }
}

/// A file of a header's page and four more: a leaf, a branch, a leaf's value's first page and a page of zeros.
/// Changed as `edits` says, cut to a length it says, and opened as a store, which is then asked for every page.
fn a_store(sealed: bool, edits: &[u8]) {
    let mut bytes = vec![0; 5 * PAGE];
    let header = file::Header::new(PAGE as u32, [0xA5; 16]).expect("a page size");
    bytes[..file::Header::BYTES].copy_from_slice(&header.to_bytes());
    bytes[PAGE..2 * PAGE].copy_from_slice(&a_leaf());
    bytes[2 * PAGE..3 * PAGE].copy_from_slice(&a_branch());
    bytes[3 * PAGE..4 * PAGE].fill(0x5A);
    let (cut, edits) = edits.split_first().unwrap_or((&0, &[]));
    // Four bytes a change: a place of three bytes, anywhere in the file, and what to put there.
    for change in edits.as_chunks::<4>().0 {
        let at = usize::from(change[0]) | usize::from(change[1]) << 8 | usize::from(change[2]) << 16;
        let at = at % bytes.len();
        bytes[at] = change[3];
    }
    if sealed {
        for page in bytes[PAGE..3 * PAGE].as_chunks_mut::<PAGE>().0 {
            let _ = page::seal(page);
        }
    }
    // One time in four the file is cut short, at any byte.
    if cut % 4 == 0 {
        let keep = usize::from(*cut) * bytes.len() / 256;
        bytes.truncate(keep);
    }
    let open = || {
        let mut file = Sim::new();
        file.grow(bytes.len() as u64).expect("the simulated file grows");
        file.write(0, &bytes).expect("the simulated file is written");
        Store::open(file).ok()
    };
    // What a store asked of the system since its file was made: bytes the file has, and nothing else. A page
    // past the end is refused by the store, which knows where the file ends, and not by the system.
    let asked = |store: &Store<Sim>| {
        for (asked, _) in store.file().log().into_iter().skip(2) {
            match asked {
                Asked::CopyOut { at, len } => {
                    let has = bytes.len();
                    assert!(at + len as u64 <= has as u64, "{len} bytes at {at} were asked of a file of {has}");
                }
                other => panic!("reading a file asked the system for {other:?}"),
            }
        }
    };
    let Some(mut store) = open() else { return };
    assert!(store.end() <= (bytes.len() / store.page_size()) as u64, "a store that ends past its file");
    let mut kept = Kept::new(2);
    for number in 1..8 {
        let page = page_number(number);
        // What a parent would say of the page as it is, if it has a header; and what no parent says of it.
        let as_it_is = bytes.get(number as usize * PAGE..(number as usize + 1) * PAGE).and_then(|page| {
            let header = page::Header::read(page).ok()?;
            Some((u32::from_le_bytes([page[4], page[5], page[6], page[7]]), header.stamp))
        });
        for expected in [None, as_it_is, Some((0xAABB_CC00, Seq::new(2, 5))), None] {
            if let Ok(found) = store.page(&mut kept, page, expected) {
                assert!(number < store.end() && found.len() == store.page_size());
                read(&found);
            }
            // A store that found a page it does not believe answers nothing more: the rest is asked of another.
            if store.is_poisoned() {
                asked(&store);
                store = open().expect("it opened before");
                kept = Kept::new(2);
            }
        }
        // Bytes that lie in pages of their own, from every page, at lengths that end within the file and past it.
        let page_len = PAGE as u64;
        for (skip, len) in
            [(0, 1), (0, PAGE), (page_len - 1, 2), (0, 4 * PAGE), (u64::MAX, 1), (3 * page_len, PAGE + 1)]
        {
            let mut into = vec![0; len];
            if store.read_spilled(page, skip, &mut into).is_ok() {
                let end = (number * page_len).saturating_add(skip).saturating_add(len as u64);
                assert!(end <= bytes.len() as u64, "bytes were read from past the end of the file");
            }
        }
    }
    asked(&store);
}

/// Give `data` to everything that reads a file. The first byte says what is made of the rest.
///
/// # Panics
///
/// If something that reads a file does what the module says it never does.
pub fn any_bytes(data: &[u8]) {
    let Some((how, rest)) = data.split_first() else { return };
    let sealed = how & 4 != 0;
    let changed = |mut page: Vec<u8>| {
        edit(&mut page, rest);
        if sealed {
            let _ = page::seal(&mut page);
        }
        page
    };
    match how & 3 {
        0 => read(&rest[..rest.len().min(1 << 16)]),
        1 => read(&changed(a_leaf())),
        2 => read(&changed(a_branch())),
        _ => a_store(sealed, rest),
    }
}
