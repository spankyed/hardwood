//! W8's reading at 2 million rows (#306, track.md W8, for hardwood-performance): by the old rule
//! (`Db::join_as_before`) and the new, trees of 2 million rows at 4 KiB, put in no order 10,000 to a commit; then
//! every second key deleted, 10,000 to a commit. For each: the tree's height and pages, and over 1,000 settled
//! one-key commits, how many wrote tree pages besides their path, as `page_sizes` (#285) counts them.
//!
//! Written before it is run:
//! - The old rule's rates on the tree as built are #285's: 16 commits of 1,000 at 8-byte keys, 20 at 16, 81 at 64.
//!   The same code builds the same tree, so a different figure is a fault in this reading.
//! - On the tree as built, the new rule's commits past the path are the joins that change a boundary, each made once:
//!   at most 10 of 1,000 at each key length.
//! - With every second key deleted, the two rules end at the same height, and the new rule's tree has at least the
//!   old rule's pages and at most 2 in 100 more (as #306's shrinking test held at 30,000 rows).
//! - On the halved tree, the deletes have settled every leaf they touched many times over, so what the new rule
//!   leaves small is what a join would cut back: its commits past the path are at most 10 of 1,000. The old rule
//!   joins those again at each commit that meets one, so its rate is above its rate on the tree as built.
//!
//! Read at 09bd025 (run 48439665669): the first three held; the fourth did not. Halved, the new rule wrote past the
//! path in 1, 62 and 54 commits of 1,000, and its tree had fewer pages than the old rule's, not more. So, written
//! before the second run: if what the new rule writes past the path on the halved tree is a rebalance made once, the
//! same 1,000 commits again write past the path in none of them by the new rule, and 1,000 commits of keys not met
//! yet write past it about as often as the first 1,000 did. The old rule, which joins a pair the write cuts back
//! again each time it meets one, writes past it in the repeat about as often as in the first.
//!
//! Run by hand: `cargo run --release -p hardwood-checks --example w8_reading`.

use std::cell::Cell;
use std::cmp::Ordering;

use hardwood_checks::walk::walk;
use hardwood_format::page::{self, Kind};
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{At, Db, Layout};
use hardwood_sim::{Asked, Call, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const TREE: &[u8] = b"t";
const PAGE: u32 = 4096;
const COUNT: u64 = 2_000_000;
const KEY_LENGTHS: [usize; 3] = [8, 16, 64];
const VALUE: usize = 32;
const BATCH: u64 = 10_000;
/// How many commits of the same kind follow the build before the ones counted.
const MORE: u64 = 10;
/// How many settled one-key commits are counted.
const SETTLED: u64 = 1000;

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

/// A tree of `COUNT` rows of keys of `key_len` bytes, put in no order, `BATCH` to a commit, by the old rule or the new.
fn made(key_len: usize, old: bool) -> Db<Counting> {
    let mut db = Db::create(counting(), PAGE, WHICH).expect("an empty file takes a database");
    if old {
        db.join_as_before();
    }
    db.begin().expect("it begins");
    db.create_tree(TREE, Layout::default()).expect("the tree is made");
    db.commit().expect("it is committed");
    let mut n = 0;
    while n < COUNT {
        db.begin().expect("it begins");
        for n in n..(n + BATCH).min(COUNT) {
            db.put(TREE, &key(n, key_len), &value(n, VALUE)).expect("it is put");
        }
        db.commit().expect("it is committed");
        forget_log(&mut db);
        n += BATCH;
    }
    db
}

/// Every second key deleted, `BATCH` to a commit.
fn halved(db: &mut Db<Counting>, key_len: usize) {
    let mut n = 0;
    while n < COUNT {
        db.begin().expect("it begins");
        for n in (n..(n + 2 * BATCH).min(COUNT)).step_by(2) {
            assert!(db.delete(TREE, &key(n, key_len)).expect("it is deleted"), "it was there");
        }
        db.commit().expect("it is committed");
        forget_log(db);
        n += 2 * BATCH;
    }
}

/// The tree's height, from a cold read of a key that is there, less the catalog's; and the leaves and branches the
/// whole file reaches.
fn shape(db: &mut Db<Counting>, key_len: usize) -> (u8, u64, u64) {
    db.forget();
    forget_log(db);
    db.get(At::Newest, TREE, &key(1, key_len)).expect("it is read").expect("it is there");
    let cold = db.store().file().sim.asked(Call::CopyOut).0;
    let root = db.root(At::Newest).expect("it is read").expect("there is a tree");
    let height = u8::try_from(cold).expect("a few levels") - root.height;
    let walked = walk(db.store().file().sim.bytes(), Some((root.child, root.height))).expect("it walks");
    (height, walked.leaves, walked.branches)
}

/// Tree pages a one-key commit wrote.
fn tree_pages(db: &mut Db<Counting>, round: u64, key_len: usize, live: impl Fn(u64) -> u64) -> usize {
    forget_log(db);
    db.begin().expect("it begins");
    db.put(TREE, &key(live((COUNT / 3 + round * 7) % COUNT), key_len), &value(round, VALUE)).expect("it is put");
    db.commit().expect("it is committed");
    let size = db.store().page_size();
    let mut tree = 0;
    for (asked, _) in db.store().file().sim.log() {
        if let Asked::Write { bytes, .. } = asked {
            for one in bytes.chunks(size) {
                if matches!(page::Header::read(one).map(|header| header.kind), Ok(Kind::Leaf | Kind::Branch)) {
                    tree += 1;
                }
            }
        }
    }
    tree
}

/// Over `SETTLED` one-key commits of keys that are there: the path's pages, how many commits wrote other tree pages,
/// and how many pages past the path they wrote in all.
fn settled(db: &mut Db<Counting>, key_len: usize, live: impl Fn(u64) -> u64 + Copy) -> (usize, u64, usize) {
    settled_from(db, key_len, live, 0)
}

/// As [`settled`], its commits' keys taken from round `from` on.
fn settled_from(
    db: &mut Db<Counting>,
    key_len: usize,
    live: impl Fn(u64) -> u64 + Copy,
    from: u64,
) -> (usize, u64, usize) {
    db.forget();
    forget_log(db);
    db.get(At::Newest, TREE, &key(live(COUNT / 2), key_len)).expect("it is read").expect("it is there");
    let path = moved(db, Call::CopyOut).0;
    if from == 0 {
        for round in 0..=MORE {
            tree_pages(db, round, key_len, live);
        }
    }
    let (mut commits, mut pages) = (0, 0);
    for round in 0..SETTLED {
        let tree = tree_pages(db, from + MORE + 1 + round, key_len, live);
        if tree != path {
            commits += 1;
            pages += tree.abs_diff(path);
        }
    }
    (path, commits, pages)
}

fn main() {
    println!();
    println!(
        "2 million rows at 4 KiB, by the old rule and the new. Settled: {SETTLED} one-key commits; past the path: those that wrote other tree pages, and the pages past the path in all."
    );
    println!();
    println!(
        "| key | rule | as built: height, leaves, branches | settled: path, past the path, pages | halved: height, leaves, branches | settled: path, past the path, pages |"
    );
    println!("| --- | --- | --- | --- | --- | --- |");
    let mut again_lines = Vec::new();
    for key_len in KEY_LENGTHS {
        for old in [true, false] {
            let mut db = made(key_len, old);
            let built = shape(&mut db, key_len);
            let built_settled = settled(&mut db, key_len, |n| n);
            halved(&mut db, key_len);
            let half = shape(&mut db, key_len);
            // Only odd keys are left: a key numbered n is read as the odd one at or after it.
            let half_settled = settled(&mut db, key_len, |n| (n | 1) % COUNT);
            // The same keys again, and then keys not met yet.
            let again = settled_from(&mut db, key_len, |n| (n | 1) % COUNT, 0);
            let fresh = settled_from(&mut db, key_len, |n| (n | 1) % COUNT, 100_000);
            let rule = if old { "old" } else { "new" };
            again_lines.push(format!(
                "| {key_len} | {rule} | {}, {} | {}, {} | {}, {} |",
                half_settled.1, half_settled.2, again.1, again.2, fresh.1, fresh.2
            ));
            println!(
                "| {key_len} | {rule} | {}, {}, {} | {}, {}, {} | {}, {}, {} | {}, {}, {} |",
                built.0,
                built.1,
                built.2,
                built_settled.0,
                built_settled.1,
                built_settled.2,
                half.0,
                half.1,
                half.2,
                half_settled.0,
                half_settled.1,
                half_settled.2
            );
        }
    }
    println!();
    println!(
        "Halved, {SETTLED} one-key commits past the path (commits, pages): the first, the same keys again, and keys not met yet."
    );
    println!();
    println!("| key | rule | first | the same again | not met yet |");
    println!("| --- | --- | --- | --- | --- |");
    for line in again_lines {
        println!("{line}");
    }
}
