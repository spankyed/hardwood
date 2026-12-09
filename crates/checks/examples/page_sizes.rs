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
//! Run by hand: `cargo run --release -p hardwood-checks --example page_sizes`. It makes 27 trees, the largest of 2
//! million rows, one at a time in memory, which takes minutes in release. It is an example and not a test so that
//! no check runs it: the night's `--ignored` tests run in debug, where it would take hours.

use std::cell::Cell;
use std::cmp::Ordering;

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{At, Db, Layout};
use hardwood_sim::machine::Machine;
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

/// The simulated file, with the bytes the kernel asks it to sum counted: every page it reads that it does not yet
/// believe is held to its CRC32C, which the file takes. A page written is sealed in the kernel, not here.
struct Counting {
    sim: Sim,
    summed: Cell<u64>,
}

impl File for Counting {
    fn len(&self) -> u64 {
        self.sim.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.sim.copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.sim.compare(at, len, with)
    }

    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        self.summed.set(self.summed.get() + input.len() as u64);
        self.sim.crc32c(before, input)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.sim.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.sim.grow(len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        self.sim.punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        self.sim.cut(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.sim.sync()
    }

    fn syncs(&self) -> bool {
        self.sim.syncs()
    }
}

fn counting() -> Counting {
    Counting { sim: Sim::new(), summed: Cell::new(0) }
}

/// The bytes summed since the log was last forgotten.
fn summed(db: &Db<Counting>) -> u64 {
    db.store().file().summed.get()
}

/// How many calls of a kind, and how many bytes they moved, since the log was last forgotten.
fn moved(db: &Db<Counting>, call: Call) -> (usize, usize) {
    let log = db.store().file().sim.log();
    let bytes = log.iter().map(|(asked, _)| match asked {
        Asked::CopyOut { len, .. } if call == Call::CopyOut => *len,
        Asked::Write { bytes, .. } if call == Call::Write => bytes.len(),
        _ => 0,
    });
    (db.store().file().sim.asked(call).0, bytes.sum())
}

fn forget_log(db: &mut Db<Counting>) {
    let file = db.store_mut().file_mut();
    file.sim.forget_log();
    file.summed.set(0);
}

/// A tree of `count` rows of keys of `key_len` bytes, put in no order, `BATCH` to a commit.
fn made(page: u32, count: u64, key_len: usize) -> Db<Counting> {
    let mut db = Db::create(counting(), page, WHICH).expect("an empty file takes a database");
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
    height: u8,
    cold_pages: usize,
    cold_bytes: usize,
    kept_pages_per_read: f64,
    one_key: (usize, usize, u64),
    hundred_spread: (usize, usize, u64),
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
    // The tree's own height: the pages a cold read takes, less the catalog's. No row here lies in pages of its own.
    let catalog = db.root(At::Newest).expect("it is read").expect("there is a tree").height;
    let height = u8::try_from(cold_pages).expect("a few levels") - catalog;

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
    let one_key = written(&db);
    forget_log(&mut db);
    db.begin().expect("it begins");
    for n in 0..100 {
        db.put(TREE, &key(n * (count / 100), key_len), &value(2, VALUE)).expect("it is put");
    }
    db.commit().expect("it is committed");
    let hundred_spread = written(&db);

    // A scan of a thousand rows, cold.
    db.forget();
    forget_log(&mut db);
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let rows = db.scan(At::Newest, TREE, &all, false, READS as usize).expect("it is scanned");
    assert_eq!(rows.len(), READS as usize);
    let scan_pages = moved(&db, Call::CopyOut).0;

    Counted { height, cold_pages, cold_bytes, kept_pages_per_read, one_key, hundred_spread, scan_pages, file_bytes }
}

/// What a commit wrote, in calls and bytes, and the bytes it summed.
fn written(db: &Db<Counting>) -> (usize, usize, u64) {
    let (calls, bytes) = moved(db, Call::Write);
    (calls, bytes, summed(db))
}

/// The tree's height E2's arithmetic gives, of full pages: a leaf holds rows of the key, the value and seven bytes
/// of cell in what a page has past its 18 of header, and a branch a child in 50 bytes and its key.
fn expected_height(page: u32, count: u64, key_len: usize) -> u8 {
    let rows_in_a_leaf = (f64::from(page) - 18.0) / (7.0 + key_len as f64 + VALUE as f64);
    let fanout = f64::from(page) / (50.0 + key_len as f64);
    let leaves = (count as f64 / rows_in_a_leaf).ceil();
    let branches = if leaves <= 1.0 { 0.0 } else { (leaves.ln() / fanout.ln()).ceil() };
    1 + branches as u8
}

/// What the journal takes for a commit, through the commit layer at `page`: of one key and of a hundred spread, in a
/// database of 100 thousand rows of 16-byte keys.
fn journal_bytes(page: u32) -> (u64, u64) {
    const ROWS: u64 = 100_000;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), page, WHICH, 4096 * LEAST, 1).expect("it is made");
    let mut n = 0;
    while n < ROWS {
        let to = (n + BATCH).min(ROWS);
        hold.transact(|db| (n..to).try_for_each(|n| db.put(TREE, &key(n, 16), &value(n, VALUE)).map(|_| ())))
            .expect("it is committed");
        n = to;
    }
    let mut taken = |puts: &[u64]| {
        let before = hold.journal().tail();
        hold.transact(|db| puts.iter().try_for_each(|n| db.put(TREE, &key(*n, 16), &value(3, VALUE)).map(|_| ())))
            .expect("it is committed");
        let after = hold.journal().tail();
        assert_eq!(after.segment, before.segment, "the segment is large enough for one commit");
        after.at - before.at
    };
    let one = taken(&[ROWS / 3]);
    let spread: Vec<u64> = (0..100).map(|n| n * (ROWS / 100)).collect();
    (one, taken(&spread))
}

/// Where a row spills: a commit of one row of a value of `len` bytes into an empty tree, in pages written.
fn spill_pages(page: u32, len: usize) -> usize {
    let mut db = Db::create(counting(), page, WHICH).expect("an empty file takes a database");
    db.begin().expect("it begins");
    db.create_tree(TREE, Layout::default()).expect("the tree is made");
    db.commit().expect("it is committed");
    forget_log(&mut db);
    db.begin().expect("it begins");
    db.put(TREE, &key(1, 16), &value(1, len)).expect("it is put");
    db.commit().expect("it is committed");
    moved(&db, Call::Write).0
}

fn main() {
    println!(
        "| page | rows | key | height: counted, E2's | cold read: pages, bytes | kept: pages a read | commit of 1: writes, bytes, summed on reads | commit of 100 spread: writes, bytes, summed on reads | scan of 1000: pages | file bytes |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for page in PAGES {
        for count in COUNTS {
            for key_len in KEY_LENGTHS {
                let c = counted(page, count, key_len);
                let expected = expected_height(page, count, key_len);
                let as_said = if c.height == expected { "as said" } else { "NOT as said" };
                println!(
                    "| {page} | {count} | {key_len} | {}, {expected} ({as_said}) | {}, {} | {:.2} | {}, {}, {} | {}, {}, {} | {} | {} |",
                    c.height,
                    c.cold_pages,
                    c.cold_bytes,
                    c.kept_pages_per_read,
                    c.one_key.0,
                    c.one_key.1,
                    c.one_key.2,
                    c.hundred_spread.0,
                    c.hundred_spread.1,
                    c.hundred_spread.2,
                    c.scan_pages,
                    c.file_bytes
                );
            }
        }
    }
    println!();
    println!("| page | journal bytes, commit of 1 | commit of 100 spread |");
    println!("| --- | --- | --- |");
    for page in PAGES {
        let (one, spread) = journal_bytes(page);
        println!("| {page} | {one} | {spread} |");
    }
    println!();
    println!("| page | row of 400 B: writes | 2 KiB | 6 KiB |");
    println!("| --- | --- | --- | --- |");
    for page in PAGES {
        let [a, b, c] = [400, 2048, 6144].map(|len| spill_pages(page, len));
        println!("| {page} | {a} | {b} | {c} |");
    }
    println!();
    println!(
        "Bytes hashed are not counted: the tree's hashes are taken in the kernel, where no file sees them. Bytes summed are counted only as the file is asked for a CRC32C, which is when a page is read and checked (store.rs) or a root followed: a page written is sealed by `page::seal` and `page::checksum` in the kernel, so what a commit sums of what it writes is not in the column."
    );
}
