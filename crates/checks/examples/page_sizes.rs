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
//! Three ways of building (the last table), written before it was run: put in no order, leaves end about two
//! thirds full and branches as well, as the tables above have them; put in order, and loaded (`Db::load_inside`,
//! rows given in order and the tree planted), every leaf and branch but the last of each level is filled to the end,
//! so the tree has about two thirds of the pages and is no higher, and a cold read takes no more pages. A load holds
//! about 275 bytes a leaf it has written (#293's figure), so about 7 MB for 2 million rows of 16-byte keys at 4 KiB,
//! and a quarter of that at 16 KiB.
//!
//! Run by hand: `cargo run --release -p hardwood-checks --example page_sizes`. It makes 27 trees, the largest of 2
//! million rows, one at a time in memory, which takes minutes in release. It is an example and not a test so that
//! no check runs it: the night's `--ignored` tests run in debug, where it would take hours.

use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::BTreeMap;

use hardwood_checks::walk::walk;
use hardwood_format::branch::{Branch, Child};
use hardwood_format::page::{self, Kind};
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{At, Db, Layout, Load};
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
/// How many commits of the same kind follow the first after the build, before the one read as settled.
const MORE: usize = 10;
/// How many settled one-key commits are counted for how often the chain is written whole.
const SETTLED: usize = 1000;
/// The children a branch entry might be made thinner to, in bytes, against its 50: 34, the stamps as differences
/// and the count in the bytes it needs (track.md E2); and 30, the least a thinned child can be. 26 would be the page,
/// its sum and the hash alone, which is not a way.
const THINNER: [usize; 2] = [34, 30];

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
    catalog: u8,
    branch_entries: f64,
    /// A branch's bytes in entries, on average, and an entry's bytes but its child's, on average.
    branch_used: f64,
    entry_beside_child: f64,
    tree_leaves: u64,
    cold_pages: usize,
    cold_bytes: usize,
    kept_pages_per_read: f64,
    one_key: [Wrote; 2],
    hundred_spread: [Wrote; 2],
    scan_pages: usize,
    file_bytes: u64,
    end_bytes: u64,
}

/// What one commit wrote, its pages told apart by the kind each says it is, and the space as the commit began.
#[derive(Clone, Copy, Default)]
struct Wrote {
    calls: usize,
    bytes: usize,
    /// Leaves and branches: the tree's path and the catalog's.
    tree: usize,
    /// Pages of the space chain: what the commit says of the file's space.
    space: usize,
    /// Any other kind, or a page whose header does not read.
    other: usize,
    summed: u64,
    /// The bytes of pages the write held in memory just before it was committed.
    held: usize,
    free_extents: usize,
    waiting_extents: usize,
}

impl std::fmt::Display for Wrote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let other = if self.other == 0 { String::new() } else { format!(" +{} other", self.other) };
        write!(
            f,
            "{}, {}+{}{other}, {}; {}/{}; held {}",
            self.calls, self.tree, self.space, self.summed, self.free_extents, self.waiting_extents, self.held
        )
    }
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
    // `catalog` is its height: what a commit of a key in the tree changes is the tree's path and the catalog's.

    // Point reads kept: a thousand more after a thousand to warm what is kept, averaged.
    for n in 0..READS {
        db.get(At::Newest, TREE, &key(n * 7919 % count, key_len)).expect("it is read");
    }
    forget_log(&mut db);
    for n in 0..READS {
        db.get(At::Newest, TREE, &key((n * 104_729 + 13) % count, key_len)).expect("it is read");
    }
    let kept_pages_per_read = moved(&db, Call::CopyOut).0 as f64 / READS as f64;

    // A commit of one key, and of a hundred spread over the tree: the first after the build, which frees what the
    // build's last commit left waiting, and the last of `MORE` more of the same kind, read as settled.
    let one = |db: &mut Db<Counting>, round: u64| {
        db.put(TREE, &key((count / 3 + round * 7) % count, key_len), &value(round, VALUE)).map(|_| ())
    };
    let one_key = [
        committed(&mut db, 0, one),
        (1..=MORE as u64).fold(Wrote::default(), |_, round| committed(&mut db, round, one)),
    ];
    let spread = |db: &mut Db<Counting>, round: u64| {
        (0..100).try_for_each(|n| {
            db.put(TREE, &key((n * (count / 100) + round) % count, key_len), &value(round, VALUE)).map(|_| ())
        })
    };
    let hundred_spread = [
        committed(&mut db, 0, spread),
        (1..=MORE as u64).fold(Wrote::default(), |_, round| committed(&mut db, round, spread)),
    ];

    // What a branch holds, on average, of the tree and the catalog as they stand: every page but the roots is an
    // entry of a branch.
    let root = db.root(At::Newest).expect("it is read").expect("there is a tree");
    let walked = walk(db.store().file().sim.bytes(), Some((root.child, root.height))).expect("it walks");
    let roots = walked.trees + 1;
    let branch_entries = if walked.branches == 0 {
        0.0
    } else {
        (walked.leaves + walked.branches - roots) as f64 / walked.branches as f64
    };
    let end_bytes = db.store().end() * u64::from(page);
    // A branch's entries counted in bytes, read from every branch the walk reached: what a thinner child would
    // leave room for is arithmetic from these, and marked so.
    let file = db.store().file().sim.bytes();
    let size = page as usize;
    let (mut used, mut entries) = (0usize, 0usize);
    for &at in &walked.reached {
        let bytes = &file[at as usize * size..(at as usize + 1) * size];
        if page::Header::read(bytes).map(|header| header.kind) == Ok(Kind::Branch) {
            let branch = Branch::open(bytes).expect("a branch reached opens");
            for entry in branch.entries() {
                used += entry.expect("an entry reads").bytes();
                entries += 1;
            }
        }
    }
    let branches = walked.branches.max(1) as f64;
    let branch_used = used as f64 / branches;
    let entry_beside_child = if entries == 0 { 0.0 } else { used as f64 / entries as f64 - Child::BYTES as f64 };
    // The catalog of one tree is a leaf.
    let tree_leaves = walked.leaves - 1;

    // A scan of a thousand rows, cold.
    db.forget();
    forget_log(&mut db);
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let rows = db.scan(At::Newest, TREE, &all, false, READS as usize).expect("it is scanned");
    assert_eq!(rows.len(), READS as usize);
    let scan_pages = moved(&db, Call::CopyOut).0;

    Counted {
        height,
        catalog,
        branch_entries,
        branch_used,
        entry_beside_child,
        tree_leaves,
        cold_pages,
        cold_bytes,
        kept_pages_per_read,
        one_key,
        hundred_spread,
        scan_pages,
        file_bytes,
        end_bytes,
    }
}

/// Commit what `write` puts, and say what it wrote, each page told apart by its header's kind.
fn committed(
    db: &mut Db<Counting>,
    round: u64,
    write: impl Fn(&mut Db<Counting>, u64) -> Result<(), hardwood_kernel::tree::Error>,
) -> Wrote {
    let space = db.space();
    let (free_extents, waiting_extents) = (space.free().count(), space.queued().count());
    forget_log(db);
    db.begin().expect("it begins");
    write(db, round).expect("it is put");
    let size = db.store().page_size();
    let held = db.held_pages() * size;
    db.commit().expect("it is committed");
    let mut wrote = Wrote { free_extents, waiting_extents, held, summed: summed(db), ..Wrote::default() };
    for (asked, _) in db.store().file().sim.log() {
        if let Asked::Write { bytes, .. } = asked {
            wrote.calls += 1;
            wrote.bytes += bytes.len();
            for one in bytes.chunks(size) {
                match page::Header::read(one).map(|header| header.kind) {
                    Ok(Kind::Leaf | Kind::Branch) => wrote.tree += 1,
                    Ok(Kind::Space) => wrote.space += 1,
                    _ => wrote.other += 1,
                }
            }
        }
    }
    wrote
}

/// How a tree is built: put in no order, put in order, or loaded in order and planted.
#[derive(Clone, Copy)]
enum Built {
    Random,
    InOrder,
    Loaded,
}

impl std::fmt::Display for Built {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Built::Random => "no order",
            Built::InOrder => "in order",
            Built::Loaded => "loaded",
        })
    }
}

/// A tree built one of the three ways: its height and a cold read's pages, its leaves and branches, the rows a leaf
/// and the entries a branch on average, and for a load the most it held in memory, read every thousand rows.
fn built(page: u32, count: u64, key_len: usize, how: Built) -> String {
    let mut db = match how {
        Built::Random => made(page, count, key_len),
        Built::InOrder | Built::Loaded => {
            let mut keys: Vec<(Vec<u8>, u64)> = (0..count).map(|n| (key(n, key_len), n)).collect();
            keys.sort_unstable();
            let mut db = Db::create(counting(), page, WHICH).expect("an empty file takes a database");
            let mut held = 0;
            if let Built::InOrder = how {
                db.begin().expect("it begins");
                db.create_tree(TREE, Layout::default()).expect("the tree is made");
                db.commit().expect("it is committed");
                for batch in keys.chunks(BATCH as usize) {
                    db.begin().expect("it begins");
                    for (key, n) in batch {
                        db.put(TREE, key, &value(*n, VALUE)).expect("it is put");
                    }
                    db.commit().expect("it is committed");
                    forget_log(&mut db);
                }
            } else {
                db.begin().expect("it begins");
                let mut load: Load = db.load_inside(Layout::default()).expect("a write is open");
                for (at, (key, n)) in keys.iter().enumerate() {
                    db.load_row(&mut load, key, &value(*n, VALUE)).expect("it is loaded");
                    if at % 1_000 == 999 {
                        held = held.max(load.held());
                    }
                }
                held = held.max(load.held());
                let planted = db.loaded(&mut load).expect("it is loaded").expect("it has rows");
                db.plant(TREE, &planted).expect("it is planted");
                db.commit().expect("it is committed");
                forget_log(&mut db);
            }
            LOAD_HELD.set(held);
            db
        }
    };
    db.forget();
    forget_log(&mut db);
    db.get(At::Newest, TREE, &key(count / 2, key_len)).expect("it is read").expect("it is there");
    let cold = moved(&db, Call::CopyOut).0;
    let root = db.root(At::Newest).expect("it is read").expect("there is a tree");
    let height = cold - usize::from(root.height);
    let walked = walk(db.store().file().sim.bytes(), Some((root.child, root.height))).expect("it walks");
    let roots = walked.trees + 1;
    let entries = (walked.leaves + walked.branches - roots) as f64 / walked.branches.max(1) as f64;
    // The catalog of one tree is a leaf.
    let leaves = walked.leaves - 1;
    let held = match how {
        Built::Loaded => {
            let held = LOAD_HELD.get();
            format!("{held} ({} a leaf)", held / leaves.max(1) as usize)
        }
        Built::Random | Built::InOrder => "-".to_string(),
    };
    format!(
        "| {page} | {count} | {key_len} | {how} | {height} | {cold} | {leaves} | {} | {:.1} | {:.1} | {held} |",
        walked.branches,
        count as f64 / leaves as f64,
        entries
    )
}

thread_local! {
    /// The most the last load held, in bytes.
    static LOAD_HELD: Cell<usize> = const { Cell::new(0) };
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

/// The tree's height if a branch's entries took `child` bytes for their child and the rest as counted, its
/// branches as full in bytes as counted: arithmetic, not a reading.
fn height_if(c: &Counted, child: usize) -> u8 {
    let fanout = c.branch_used / (c.entry_beside_child + child as f64);
    let mut levels = 1u8;
    let mut under = c.tree_leaves as f64;
    while under > 1.0 {
        under = (under / fanout).ceil();
        levels += 1;
    }
    levels
}

/// Over `SETTLED` one-key commits after the first `MORE` + 1, the chain's pages each wrote and how often its tree
/// pages were not the path.
fn settled(page: u32, count: u64, key_len: usize) -> String {
    let mut db = made(page, count, key_len);
    db.forget();
    forget_log(&mut db);
    db.get(At::Newest, TREE, &key(count / 2, key_len)).expect("it is read").expect("it is there");
    let path = moved(&db, Call::CopyOut).0;
    let one = |db: &mut Db<Counting>, round: u64| {
        db.put(TREE, &key((count / 3 + round * 7) % count, key_len), &value(round, VALUE)).map(|_| ())
    };
    for round in 0..=MORE as u64 {
        committed(&mut db, round, one);
    }
    let (mut chain, mut most, mut whole, mut off_path) = (0usize, 0usize, BTreeMap::new(), BTreeMap::new());
    for round in 0..SETTLED as u64 {
        let wrote = committed(&mut db, MORE as u64 + 1 + round, one);
        chain += wrote.space;
        most = most.max(wrote.space);
        if wrote.space > 1 {
            *whole.entry(wrote.space).or_insert(0) += 1;
        }
        if wrote.tree != path {
            *off_path.entry(wrote.tree).or_insert(0) += 1;
        }
    }
    let said = |map: &BTreeMap<usize, usize>| {
        if map.is_empty() {
            "none".to_string()
        } else {
            map.iter().map(|(pages, times)| format!("{pages} pages x{times}")).collect::<Vec<_>>().join(", ")
        }
    };
    format!(
        "| {page} | {count} | {key_len} | {path} | {:.2} | {most} | {} | {} |",
        chain as f64 / SETTLED as f64,
        said(&whole),
        said(&off_path)
    )
}

fn main() {
    let mut commits = Vec::new();
    println!(
        "| page | rows | key | height: counted, E2's | branch: entries, counted | cold read: pages, bytes | kept: pages a read | scan of 1000: pages | file bytes | given out: end x page |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for page in PAGES {
        for count in COUNTS {
            for key_len in KEY_LENGTHS {
                let c = counted(page, count, key_len);
                let expected = expected_height(page, count, key_len);
                let as_said = if c.height == expected { "as said" } else { "NOT as said" };
                println!(
                    "| {page} | {count} | {key_len} | {}, {expected} ({as_said}) | {:.1} | {}, {} | {:.2} | {} | {} | {} |",
                    c.height,
                    c.branch_entries,
                    c.cold_pages,
                    c.cold_bytes,
                    c.kept_pages_per_read,
                    c.scan_pages,
                    c.file_bytes,
                    c.end_bytes
                );
                commits.push((page, count, key_len, c));
            }
        }
    }
    println!();
    println!(
        "Each commit: calls, pages written as tree (leaves and branches) + space chain, bytes summed on reads; then the free and the waiting extents as it began; then the bytes of pages the write held in memory before its commit, which a write spills past at BOUND pages, so at four times the bytes at 16 KiB as at 4. The first is the first commit after the build; the settled is the last of {MORE} more of the same kind. A path is the tree's height and the catalog's: what a one-key commit's tree pages must be."
    );
    println!();
    println!(
        "| page | rows | key | path | one key: first | one key: settled | 100 spread: first | 100 spread: settled |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    for (page, count, key_len, c) in &commits {
        let path = c.height + c.catalog;
        let mark =
            if c.one_key.iter().all(|w| w.tree == usize::from(path)) { "" } else { " (tree pages NOT the path)" };
        println!(
            "| {page} | {count} | {key_len} | {path}{mark} | {} | {} | {} | {} |",
            c.one_key[0], c.one_key[1], c.hundred_spread[0], c.hundred_spread[1]
        );
    }
    println!();
    println!(
        "Arithmetic, not a reading: the height each tree would have if a branch entry's child took fewer bytes than its {}, \
         the rest of an entry (its separator, slot and summary) and a branch's bytes in entries as counted above.",
        Child::BYTES
    );
    println!();
    println!(
        "| page | rows | key | branch: bytes in entries, an entry beside its child | height counted | at {} (check) | at {} | at {} |",
        Child::BYTES,
        THINNER[0],
        THINNER[1]
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    for (page, count, key_len, c) in &commits {
        println!(
            "| {page} | {count} | {key_len} | {:.0}, {:.1} | {} | {} | {} | {} |",
            c.branch_used,
            c.entry_beside_child,
            c.height,
            height_if(c, Child::BYTES),
            height_if(c, THINNER[0]),
            height_if(c, THINNER[1])
        );
    }
    let journal: Vec<(u32, u64, u64)> = PAGES
        .iter()
        .map(|&page| {
            let (one, spread) = journal_bytes(page);
            (page, one, spread)
        })
        .collect();
    println!();
    println!(
        "What a settled commit writes, pages and bytes, beside what the journal takes of it (read at 100 thousand rows of 16-byte keys, and the same at every size)."
    );
    println!();
    println!("| page | rows | key | one key: pages, bytes | journal | 100 spread: pages, bytes | journal |");
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for (page, count, key_len, c) in &commits {
        let (_, one, spread) = journal.iter().find(|(at, _, _)| at == page).copied().expect("each size is read");
        let pages = |w: &Wrote| w.tree + w.space + w.other;
        println!(
            "| {page} | {count} | {key_len} | {}, {} | {one} | {}, {} | {spread} |",
            pages(&c.one_key[1]),
            c.one_key[1].bytes,
            pages(&c.hundred_spread[1]),
            c.hundred_spread[1].bytes
        );
    }
    println!();
    println!(
        "Over {SETTLED} settled one-key commits: the chain's pages a commit on average and at most, the commits that wrote more than one, and those whose tree pages were not the path."
    );
    println!();
    println!("| page | rows | key | path | chain: pages a commit | most | more than one | tree pages not the path |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    for key_len in KEY_LENGTHS {
        println!("{}", settled(4096, 2_000_000, key_len));
    }
    println!();
    println!("| page | journal bytes, commit of 1 | commit of 100 spread |");
    println!("| --- | --- | --- |");
    for (page, one, spread) in &journal {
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
    println!();
    println!(
        "Three ways of building at 2 million rows: put in no order {BATCH} to a commit, put in order {BATCH} to a commit, and loaded in order in one write and planted. A load's most held is read every thousand rows, with what it is a leaf of the tree."
    );
    println!();
    println!(
        "| page | rows | key | built | height | cold read: pages | leaves | branches | rows a leaf | entries a branch | load: most held, bytes |"
    );
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let shapes = PAGES.iter().map(|&page| (page, 16)).chain([(4096, 8), (4096, 64)]);
    for (page, key_len) in shapes {
        for how in [Built::Random, Built::InOrder, Built::Loaded] {
            println!("{}", built(page, 2_000_000, key_len, how));
        }
    }
}
