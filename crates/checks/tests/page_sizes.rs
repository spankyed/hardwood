//! What a larger page buys, counted (`docs/track.md`, E2, for elmdb's #275): trees made at pages of 4, 8 and 16
//! KiB on the simulated file, and what each costs in pages and bytes read and written, counted from the calls the
//! kernel makes of the file. It holds no claim: it is a reading, and the decision E2 names is made from its table
//! and the times beside it.
//!
//! The figures expected before it is run (E2): at 4 KiB a branch holds a child in about 50 bytes and its key, so
//! about 60 children of 16-byte keys and 35 of 64; at 16 KiB four times that, which takes a level off between about
//! 200 thousand and 13 million keys of 16 bytes; and every page a commit writes is four times the bytes to sum,
//! hash and write. A value lies in its leaf up to about a quarter of a page.
//!
//! Run by hand: `cargo test --release -p hardwood-checks --test page_sizes -- --ignored --nocapture`. It makes 27
//! trees, the largest of 2 million rows, one at a time in memory.

use hardwood_kernel::system::File as _;
use hardwood_kernel::tree::{At, Db, Layout};
use hardwood_sim::{Asked, Call, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const TREE: &[u8] = b"t";
const PAGES: [u32; 3] = [4096, 8192, 16384];
const COUNTS: [u64; 3] = [100_000, 500_000, 2_000_000];
const KEY_LENGTHS: [usize; 3] = [8, 16, 64];
/// Every value in the trees: small enough to lie in its leaf at every page size.
const VALUE: usize = 32;
/// How many rows a commit puts while a tree is made.
const BATCH: u64 = 10_000;
/// How many point reads, and rows of a scan.
const READS: u64 = 1000;

/// The key numbered `n`, of `len` bytes: eight bytes that differ from key to key, in no order, then a filler.
fn key(n: u64, len: usize) -> Vec<u8> {
    let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) ^ 0x5851_F42D_4C95_7F2D;
    let mut key = mixed.to_be_bytes().to_vec();
    key.extend((0..len - 8).map(|at| b'a' + (at % 26) as u8));
    key
}

fn value(n: u64, len: usize) -> Vec<u8> {
    (0..len).map(|at| (n as usize + at) as u8).collect()
}

/// How many calls of a kind, and how many bytes they moved, since the log was last forgotten.
fn moved(db: &Db<Sim>, call: Call) -> (usize, usize) {
    let log = db.store().file().log();
    let bytes = log.iter().map(|(asked, _)| match asked {
        Asked::CopyOut { len, .. } if call == Call::CopyOut => *len,
        Asked::Write { bytes, .. } if call == Call::Write => bytes.len(),
        _ => 0,
    });
    (db.store().file().asked(call).0, bytes.sum())
}

fn forget_log(db: &mut Db<Sim>) {
    db.store_mut().file_mut().forget_log();
}

/// A tree of `count` rows of keys of `key_len` bytes, put in no order, `BATCH` to a commit.
fn made(page: u32, count: u64, key_len: usize) -> Db<Sim> {
    let mut db = Db::create(Sim::new(), page, WHICH).expect("an empty file takes a database");
    db.begin().expect("it begins");
    db.create_tree(TREE, Layout::default()).expect("the tree is made");
    db.commit().expect("it is committed");
    let mut n = 0;
    while n < count {
        db.begin().expect("it begins");
        for n in n..(n + BATCH).min(count) {
            db.put(TREE, &key(n, key_len), &value(n, VALUE)).expect("it is put");
        }
        db.commit().expect("it is committed");
        forget_log(&mut db);
        n += BATCH;
    }
    db
}

/// One row of the table.
struct Counted {
    cold_pages: usize,
    cold_bytes: usize,
    kept_pages_per_read: f64,
    one_key: (usize, usize),
    hundred_spread: (usize, usize),
    scan_pages: usize,
    file_bytes: u64,
}

fn counted(page: u32, count: u64, key_len: usize) -> Counted {
    let mut db = made(page, count, key_len);
    let file_bytes = db.store().file().len();

    // A point read cold: nothing kept, nothing believed, as a database just opened.
    db.forget();
    forget_log(&mut db);
    db.get(At::Newest, TREE, &key(count / 2, key_len)).expect("it is read").expect("it is there");
    let (cold_pages, cold_bytes) = moved(&db, Call::CopyOut);

    // Point reads kept: a thousand more after a thousand to warm what is kept, averaged.
    for n in 0..READS {
        db.get(At::Newest, TREE, &key(n * 7919 % count, key_len)).expect("it is read");
    }
    forget_log(&mut db);
    for n in 0..READS {
        db.get(At::Newest, TREE, &key((n * 104_729 + 13) % count, key_len)).expect("it is read");
    }
    let kept_pages_per_read = moved(&db, Call::CopyOut).0 as f64 / READS as f64;

    // A commit of one key, and of a hundred spread over the tree: what is written, in pages and bytes.
    forget_log(&mut db);
    db.begin().expect("it begins");
    db.put(TREE, &key(count / 3, key_len), &value(1, VALUE)).expect("it is put");
    db.commit().expect("it is committed");
    let one_key = moved(&db, Call::Write);
    forget_log(&mut db);
    db.begin().expect("it begins");
    for n in 0..100 {
        db.put(TREE, &key(n * (count / 100), key_len), &value(2, VALUE)).expect("it is put");
    }
    db.commit().expect("it is committed");
    let hundred_spread = moved(&db, Call::Write);

    // A scan of a thousand rows, cold.
    db.forget();
    forget_log(&mut db);
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let rows = db.scan(At::Newest, TREE, &all, false, READS as usize).expect("it is scanned");
    assert_eq!(rows.len(), READS as usize);
    let scan_pages = moved(&db, Call::CopyOut).0;

    Counted { cold_pages, cold_bytes, kept_pages_per_read, one_key, hundred_spread, scan_pages, file_bytes }
}

/// Where a row spills: a commit of one row of a value of `len` bytes into an empty tree, in pages written.
fn spill_pages(page: u32, len: usize) -> usize {
    let mut db = Db::create(Sim::new(), page, WHICH).expect("an empty file takes a database");
    db.begin().expect("it begins");
    db.create_tree(TREE, Layout::default()).expect("the tree is made");
    db.commit().expect("it is committed");
    forget_log(&mut db);
    db.begin().expect("it begins");
    db.put(TREE, &key(1, 16), &value(1, len)).expect("it is put");
    db.commit().expect("it is committed");
    moved(&db, Call::Write).0
}

#[test]
#[ignore = "a reading, not a check: 27 trees, the largest of 2 million rows, in memory; minutes in --release"]
fn what_a_larger_page_costs_counted() {
    println!(
        "| page | rows | key | cold read: pages, bytes | kept: pages a read | commit of 1: writes, bytes | commit of 100 spread: writes, bytes | scan of 1000: pages | file bytes |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for page in PAGES {
        for count in COUNTS {
            for key_len in KEY_LENGTHS {
                let c = counted(page, count, key_len);
                println!(
                    "| {page} | {count} | {key_len} | {}, {} | {:.2} | {}, {} | {}, {} | {} | {} |",
                    c.cold_pages,
                    c.cold_bytes,
                    c.kept_pages_per_read,
                    c.one_key.0,
                    c.one_key.1,
                    c.hundred_spread.0,
                    c.hundred_spread.1,
                    c.scan_pages,
                    c.file_bytes
                );
            }
        }
    }
    println!();
    println!("| page | row of 400 B: writes | 2 KiB | 6 KiB |");
    println!("| --- | --- | --- | --- |");
    for page in PAGES {
        let [a, b, c] = [400, 2048, 6144].map(|len| spill_pages(page, len));
        println!("| {page} | {a} | {b} | {c} |");
    }
}
