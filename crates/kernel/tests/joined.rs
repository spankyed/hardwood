//! A join the write would cut back where it was is left alone (`docs/track.md`, W8): what a write leaves small is
//! joined to what is beside it, except where the two, joined and cut as the write cuts them, would be cut where they
//! meet. Then the join read one page and wrote two for the same two.
//!
//! The old rule is kept as the definition (`Db::join_as_before`): over seeded writes the leaves are held to be the
//! ones it makes, commit by commit. What it cost is counted: over a settled tree a commit of one key writes its path,
//! where by the old rule some wrote a page more.

use hardwood_format::branch::Branch;
use hardwood_format::leaf::Leaf;
use hardwood_format::page::{self, Kind};
use hardwood_format::{PageNumber, catalog};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::{Asked, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;
const TREE: &[u8] = b"t";

/// The key numbered `n`, of `len` bytes: eight bytes that differ from key to key in no order, then a filler, as
/// E2's reading has them.
fn key(n: u64, len: usize) -> Vec<u8> {
    let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) ^ 0x5851_F42D_4C95_7F2D;
    let mut key = mixed.to_be_bytes().to_vec();
    key.extend((0..len - 8).map(|at| b'a' + (at % 26) as u8));
    key
}

fn value(n: u64, len: usize) -> Vec<u8> {
    (0..len).map(|at| (n as usize + at) as u8).collect()
}

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }
}

/// The shape of the tree a commit names: for each level from the leaves up, how many rows or entries each page of
/// it holds, in the order of their keys. Two trees of the same rows with the same shape have the same pages.
fn shape(db: &Db<Sim>) -> Vec<Vec<u16>> {
    let file = db.store().file().bytes();
    let read = |number: PageNumber| {
        let at = number.get() as usize * PAGE;
        &file[at..at + PAGE]
    };
    let root = db.root(At::Newest).expect("it is read").expect("there is a catalog");
    // The catalog of one tree is a leaf, and names the tree's root.
    let catalog = Leaf::open(read(root.child.page)).expect("the catalog is a leaf");
    let cell = catalog.cells().next().expect("it names the tree").expect("it is a cell");
    let entry = catalog::Entry::read(cell.value.here).expect("it is an entry");
    let (top, _, _) = entry.root.expect("the tree holds rows");
    let mut levels = vec![Vec::new(); usize::from(entry.height)];
    let mut at_level = vec![top];
    for level in (1..=entry.height).rev() {
        let mut below = Vec::new();
        for number in at_level {
            let bytes = read(number);
            levels[usize::from(level - 1)].push(page::Header::read(bytes).expect("it has a header").entries);
            if level > 1 {
                let branch = Branch::open(bytes).expect("it is a branch");
                below.extend(branch.entries().map(|entry| entry.expect("it is an entry").child.page));
            }
        }
        at_level = below;
    }
    levels
}

/// The height of the tree and of the catalog: the pages a commit of one key in it changes.
fn path(db: &Db<Sim>) -> usize {
    let root = db.root(At::Newest).expect("it is read").expect("there is a catalog");
    shape(db).len() + usize::from(root.height)
}

/// Commit what `write` puts, and say how many leaves and branches it wrote.
fn tree_pages(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) -> usize {
    db.store_mut().file_mut().forget_log();
    db.begin().expect("it begins");
    write(db);
    db.commit().expect("it is committed");
    db.store()
        .file()
        .log()
        .iter()
        .filter_map(|(asked, _)| match asked {
            Asked::Write { bytes, .. } => Some(bytes.chunks(PAGE).filter(|one| {
                matches!(page::Header::read(one).map(|header| header.kind), Ok(Kind::Leaf | Kind::Branch))
            })),
            _ => None,
        })
        .flatten()
        .count()
}

/// A tree of `count` rows of keys of `key_len` bytes and values of 32, put in no order, a thousand to a commit.
fn made(count: u64, key_len: usize, as_before: bool) -> Db<Sim> {
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    if as_before {
        db.join_as_before();
    }
    db.begin().expect("it begins");
    db.create_tree(TREE, hardwood_kernel::tree::Layout::default()).expect("the tree is made");
    db.commit().expect("it is committed");
    for from in (0..count).step_by(1000) {
        db.begin().expect("it begins");
        for n in from..(from + 1000).min(count) {
            db.put(TREE, &key(n, key_len), &value(n, 32)).expect("it is put");
        }
        db.commit().expect("it is committed");
    }
    db
}

/// How many rows the trees of the counts below are made of: three levels at every key length, at 4 KiB.
const ROWS: u64 = 30_000;
/// How many commits of one key are counted.
const ONE_KEY: u64 = 1000;

/// Over a settled tree, a commit of one key writes its path and no more, at keys of 8, 16 and 64 bytes: a half
/// left by a cut that weighs under half a page is not joined to its neighbour and cut back. By the old rule some
/// commits wrote a page more, which shows the case is reached.
#[test]
fn a_commit_of_one_key_over_a_settled_tree_writes_its_path() {
    for key_len in [8, 16, 64] {
        let mut more = [0u64; 2];
        for (as_before, more) in [false, true].into_iter().zip(&mut more) {
            let mut db = made(ROWS, key_len, as_before);
            // The commits after the build settle what it left: a few, the same keys as those counted.
            for round in 0..ONE_KEY {
                let n = (ROWS / 3 + round * 7) % ROWS;
                let wrote = tree_pages(&mut db, |db| {
                    db.put(TREE, &key(n, key_len), &value(round, 32)).expect("it is put");
                });
                let path = path(&db);
                assert!(wrote >= path, "{key_len}: a commit of one key wrote {wrote} for a path of {path}");
                *more += u64::from(wrote > path);
                if !as_before {
                    assert_eq!(wrote, path, "{key_len}, round {round}: a commit of one key writes its path");
                }
            }
        }
        eprintln!("keys of {key_len}: commits of one key that wrote past their path: none, against {} before", more[1]);
        assert_eq!(more[0], 0);
        assert!(more[1] > 0, "keys of {key_len}: by the old rule no commit wrote past its path, so nothing is shown");
    }
}

/// The leaves are the old rule's: over seeded writes of values of many sizes, deletes among them, the tree's
/// leaves hold, page by page, the rows they would by the old rule, after every commit. The branches above them
/// may differ where a join of two branches is weighed by what is in memory; how often is counted and said.
#[test]
fn the_leaves_are_those_the_old_rule_makes() {
    let mut differed = 0;
    let mut commits = 0;
    for seed in 1..=4u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut dbs = [false, true].map(|as_before| made(4000, 16, as_before));
        for _ in 0..300 {
            let ops: Vec<(u64, Option<usize>)> = (0..1 + drawn.below(20))
                .map(|_| {
                    let n = drawn.below(6000);
                    let len = drawn.below(5);
                    (n, (len > 0).then(|| [8, 32, 120, 400][len as usize - 1]))
                })
                .collect();
            for db in &mut dbs {
                db.begin().expect("it begins");
                for (n, len) in &ops {
                    match len {
                        Some(len) => {
                            db.put(TREE, &key(*n, 16), &value(*n, *len)).expect("it is put");
                        }
                        None => {
                            db.delete(TREE, &key(*n, 16)).expect("it is deleted");
                        }
                    }
                }
                db.commit().expect("it is committed");
            }
            let [now, before] = [shape(&dbs[0]), shape(&dbs[1])];
            assert_eq!(now.first(), before.first(), "seed {seed}: the leaves are the old rule's");
            differed += u64::from(now != before);
            commits += 1;
        }
    }
    eprintln!("of {commits} commits, the branches differed from the old rule's after {differed}");
}
