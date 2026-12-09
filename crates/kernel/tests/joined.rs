//! A join the write would cut back where it was is left alone (`docs/track.md`, W8): what a write leaves small is
//! joined to what is beside it, except where the two, joined and cut as the write cuts them, would be cut where they
//! meet. Then the join read one page and wrote two for the same two.
//!
//! The old rule is kept (`Db::join_as_before`) to be measured against. Over a settled tree, commits of one key made
//! again and again write past their paths at every pass by the old rule, leaving what they wrote small; by the new
//! one only to even out what was left small, once. And the tree is no higher, and hardly larger, than by the old
//! rule.

use hardwood_format::branch::Branch;
use hardwood_format::leaf::Leaf;
use hardwood_format::page::{self, Kind};
use hardwood_format::{PageNumber, catalog};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::{Asked, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;
const TREE: &[u8] = b"t";

/// The key numbered `n`, of `len` bytes: a byte all share, seven that differ from key to key in no order, then a
/// filler.
fn key(n: u64, len: usize) -> Vec<u8> {
    let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) ^ 0x5851_F42D_4C95_7F2D;
    // A first byte every key shares, so that a tree of tens of thousands of rows has leaves whose halves gain a
    // byte of prefix as one of millions does.
    let mut key = vec![b'k'];
    key.extend(&mixed.to_be_bytes()[..7]);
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

/// What a commit wrote of the tree: each leaf and branch, and whether it is under half a page, the tree's root
/// and the catalog's pages aside, which may be.
fn tree_pages(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) -> Vec<bool> {
    db.store_mut().file_mut().forget_log();
    db.begin().expect("it begins");
    write(db);
    db.commit().expect("it is committed");
    let catalog = db.root(At::Newest).expect("it is read").expect("there is a catalog").child.page.get();
    let file = db.store().file().bytes();
    let root = {
        let at = catalog as usize * PAGE;
        let leaf = Leaf::open(&file[at..at + PAGE]).expect("the catalog is a leaf");
        let cell = leaf.cells().next().expect("it names the tree").expect("it is a cell");
        let entry = catalog::Entry::read(cell.value.here).expect("it is an entry");
        entry.root.expect("the tree holds rows").0.get()
    };
    let mut wrote = Vec::new();
    for (asked, _) in db.store().file().log() {
        let Asked::Write { at, bytes } = asked else { continue };
        for (nth, one) in bytes.chunks(PAGE).enumerate() {
            let number = at / PAGE as u64 + nth as u64;
            let used = match page::Header::read(one).map(|header| header.kind) {
                Ok(Kind::Leaf) => {
                    let leaf = Leaf::open(one).expect("it is a leaf");
                    18 + leaf.prefix().len() + leaf.cells().map(|cell| cell.expect("a cell").bytes()).sum::<usize>()
                }
                Ok(Kind::Branch) => {
                    let branch = Branch::open(one).expect("it is a branch");
                    20 + branch.prefix().len()
                        + branch.entries().map(|entry| entry.expect("an entry").bytes()).sum::<usize>()
                }
                _ => continue,
            };
            wrote.push(number != root && number != catalog && used < PAGE / 2);
        }
    }
    wrote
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
/// How many commits of one key a pass is, and how many passes of the same keys are counted.
const ONE_KEY: u64 = 1000;
const PASSES: usize = 5;

/// A commit of one key over a settled tree writes past its path only to even out what was left small, once: the
/// same thousand commits made five times write past their paths no more often each time, and the last time not
/// at all, at keys of 8, 16 and 64 bytes. And a commit that writes past its path leaves nothing it wrote small,
/// which is what tells evening out from writing the same two pages again. By the old rule the last time still
/// writes past, and leaves what it wrote small: the waste came back at every touch.
#[test]
fn a_commit_of_one_key_writes_past_its_path_only_to_even_out_what_was_small() {
    for key_len in [8, 16, 64] {
        let mut passes = [[0u64; PASSES]; 2];
        let mut left_small = [0u64; 2];
        for (as_before, rule) in [false, true].into_iter().enumerate() {
            let mut db = made(ROWS, key_len, rule);
            for pass in 0..PASSES {
                for round in 0..ONE_KEY {
                    let n = (ROWS / 3 + round * 7) % ROWS;
                    let wrote = tree_pages(&mut db, |db| {
                        db.put(TREE, &key(n, key_len), &value(round + pass as u64, 32)).expect("it is put");
                    });
                    let path = path(&db);
                    assert!(
                        wrote.len() >= path,
                        "{key_len}: a commit of one key wrote {} for a path of {path}",
                        wrote.len()
                    );
                    if wrote.len() > path {
                        passes[as_before][pass] += 1;
                        left_small[as_before] += u64::from(wrote.iter().any(|small| *small));
                    }
                }
            }
        }
        let [now, before] = passes;
        eprintln!(
            "keys of {key_len}: commits past their path in each pass {now:?}, by the old rule {before:?}; left small {left_small:?}"
        );
        assert!(now.windows(2).all(|two| two[1] <= two[0]), "keys of {key_len}: {now:?} rose");
        assert_eq!(now[PASSES - 1], 0, "keys of {key_len}: the last pass wrote past its path");
        assert_eq!(left_small[0], 0, "keys of {key_len}: a commit past its path left what it wrote small");
        assert!(before[PASSES - 1] > 0 && left_small[1] > 0, "keys of {key_len}: the old rule's waste was not seen");
    }
}

/// What the change of rule does to a tree's shape, over seeded writes of values of many sizes with deletes among
/// them: after every commit the tree is no higher than by the old rule, and at the end of each run it is at most a
/// page in a hundred more, where the old rule joined three nodes into two that W8 leaves as three.
/// How often the leaves differ is said. A commit that writes past its path may leave a page small here, since a
/// split's halves each take a longer prefix than the page they were cut from.
#[test]
fn a_tree_is_no_larger_than_by_the_old_rule() {
    let (mut differed, mut commits, mut pages) = (0, 0, [0usize; 2]);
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
            assert!(now.len() <= before.len(), "seed {seed}: the tree is higher than by the old rule");
            differed += u64::from(now.first() != before.first());
            commits += 1;
        }
        let [now, before] = [shape(&dbs[0]), shape(&dbs[1])].map(|levels| levels.iter().map(Vec::len).sum::<usize>());
        // A join left alone where it would only cut back may leave one page more than a join of three would.
        assert!(now * 100 <= before * 101, "seed {seed}: {now} pages against {before} by the old rule");
        pages[0] += now;
        pages[1] += before;
    }
    eprintln!(
        "of {commits} commits the leaves differed from the old rule's after {differed}; pages at the ends {pages:?}"
    );
}

/// A tree that only shrinks: every second key of one of 30,000 rows deleted, a hundred to a commit. Its height and
/// its pages, against the old rule's, are said, and held to no higher and at most two pages in a hundred more: a node
/// left as even as a cut would make it is never less than about half full, so deletes leave no more behind.
#[test]
fn a_tree_that_only_shrinks_is_no_larger_than_by_the_old_rule() {
    for key_len in [16, 64] {
        let mut dbs = [false, true].map(|as_before| made(ROWS, key_len, as_before));
        for from in (0..ROWS).step_by(200) {
            for db in &mut dbs {
                db.begin().expect("it begins");
                for n in (from..(from + 200).min(ROWS)).step_by(2) {
                    db.delete(TREE, &key(n, key_len)).expect("it is deleted");
                }
                db.commit().expect("it is committed");
            }
        }
        let [now, before] = [shape(&dbs[0]), shape(&dbs[1])];
        let pages = |levels: &Vec<Vec<u16>>| levels.iter().map(Vec::len).sum::<usize>();
        eprintln!(
            "keys of {key_len}, every second deleted: height {} and {} pages, against {} and {} by the old rule",
            now.len(),
            pages(&now),
            before.len(),
            pages(&before)
        );
        assert!(now.len() <= before.len(), "keys of {key_len}: higher than by the old rule");
        assert!(pages(&now) * 100 <= pages(&before) * 102, "keys of {key_len}: more pages than by the old rule");
    }
}
