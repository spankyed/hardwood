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

/// Keys of `len` bytes, the first `shared` of them the same in every key.
#[derive(Clone, Copy, Debug)]
struct Keys {
    len: usize,
    shared: usize,
}

/// Keys whose first byte is shared: a tree of tens of thousands of rows of them has leaves whose halves gain a byte
/// of prefix, as one of millions does.
const SHARING_ONE: fn(usize) -> Keys = |len| Keys { len, shared: 1 };

/// The key numbered `n`: the bytes all share, then ones that differ from key to key in no order to the eighth, then
/// a filler.
fn key(n: u64, keys: Keys) -> Vec<u8> {
    let mixed = n.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29) ^ 0x5851_F42D_4C95_7F2D;
    let mut key = vec![b'k'; keys.shared];
    key.extend(&mixed.to_be_bytes()[..8 - keys.shared]);
    key.extend((0..keys.len - 8).map(|at| b'a' + (at % 26) as u8));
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

/// How many pages of the tree are under half a page, the root aside: each a neighbour read when a write touches it.
fn small_pages(db: &Db<Sim>) -> usize {
    let file = db.store().file().bytes();
    let root = db.root(At::Newest).expect("it is read").expect("there is a catalog");
    let read = |number: PageNumber| {
        let at = number.get() as usize * PAGE;
        &file[at..at + PAGE]
    };
    let catalog = Leaf::open(read(root.child.page)).expect("the catalog is a leaf");
    let cell = catalog.cells().next().expect("it names the tree").expect("it is a cell");
    let (top, _, _) = catalog::Entry::read(cell.value.here).expect("it is an entry").root.expect("it holds rows");
    let (mut small, mut at_level) = (0, vec![top]);
    while !at_level.is_empty() {
        let mut below = Vec::new();
        for number in at_level {
            let bytes = read(number);
            let used = match page::Header::read(bytes).expect("it has a header").kind {
                Kind::Branch => {
                    let branch = Branch::open(bytes).expect("it is a branch");
                    let entries: Vec<_> = branch.entries().map(|entry| entry.expect("an entry")).collect();
                    below.extend(entries.iter().map(|entry| entry.child.page));
                    20 + branch.prefix().len() + entries.iter().map(|entry| entry.bytes()).sum::<usize>()
                }
                _ => {
                    let leaf = Leaf::open(bytes).expect("it is a leaf");
                    18 + leaf.prefix().len() + leaf.cells().map(|cell| cell.expect("a cell").bytes()).sum::<usize>()
                }
            };
            small += usize::from(number != top && used < PAGE / 2);
        }
        at_level = below;
    }
    small
}

/// The height of the tree and of the catalog: the pages a commit of one key in it changes.
fn path(db: &Db<Sim>) -> usize {
    let root = db.root(At::Newest).expect("it is read").expect("there is a catalog");
    shape(db).len() + usize::from(root.height)
}

/// A leaf or branch a commit wrote: whether it is a branch, and whether it is under half a page, the tree's root
/// and the catalog's pages aside, which may be.
struct Wrote {
    branch: bool,
    small: bool,
    /// Whether it is the catalog's, which every commit writes.
    catalog: bool,
}

/// What a commit of `write` wrote of the tree.
fn tree_pages(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) -> Vec<Wrote> {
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
            let kind = page::Header::read(one).map(|header| header.kind);
            let used = match kind {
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
            let small = number != root && number != catalog && used < PAGE / 2;
            wrote.push(Wrote { branch: kind == Ok(Kind::Branch), small, catalog: number == catalog });
        }
    }
    wrote
}

/// A tree of `count` rows of `keys` and values of 32 bytes, put in no order, a thousand to a commit.
fn made(count: u64, keys: Keys, as_before: bool) -> Db<Sim> {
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
            db.put(TREE, &key(n, keys), &value(n, 32)).expect("it is put");
        }
        db.commit().expect("it is committed");
    }
    db
}

/// Settled trees of three levels at 4 KiB in which the old rule's waste comes back at every touch: in the first
/// three at branches, in the last three at leaves. Which trees have it was found by trying sizes and keys: a node
/// left under half by the cut that made it is in some and not others.
const SETTLED: [(u64, Keys); 6] = [
    (20_000, Keys { len: 8, shared: 0 }),
    (20_000, Keys { len: 32, shared: 0 }),
    (20_000, Keys { len: 64, shared: 0 }),
    (30_000, Keys { len: 8, shared: 1 }),
    (30_000, Keys { len: 16, shared: 1 }),
    (30_000, Keys { len: 64, shared: 1 }),
];
/// How many commits of one key a pass is, and how many passes of the same keys are counted.
const ONE_KEY: u64 = 1000;
const PASSES: usize = 5;

/// A commit of one key over a settled tree writes past its path only to even out what was left small, once: the
/// same thousand commits made five times write past their paths in the first time only. And a commit that writes past its path leaves nothing it wrote small, which is what tells evening out
/// from writing the same two pages again. By the old rule the last time still writes past, at leaves and at
/// branches, and leaves what it wrote small: the waste came back at every touch.
#[test]
fn a_commit_of_one_key_writes_past_its_path_only_to_even_out_what_was_small() {
    let mut at_branches = 0;
    let mut at_leaves = 0;
    for (rows, keys) in SETTLED {
        let mut passes = [[0u64; PASSES]; 2];
        let mut left_small = [0u64; 2];
        let mut cut_back = 0;
        let mut read = [[0u64; PASSES]; 2];
        let mut small = [[0usize; 2]; 2];
        for (as_before, rule) in [false, true].into_iter().enumerate() {
            let mut db = made(rows, keys, rule);
            let made_cut_back = db.joins_cut_back();
            small[as_before][0] = small_pages(&db);
            for (pass, past) in passes[as_before].iter_mut().enumerate() {
                let neighbours = db.neighbours_read();
                for round in 0..ONE_KEY {
                    let n = (rows / 3 + round * 7) % rows;
                    let read_before = db.neighbours_read();
                    let wrote = tree_pages(&mut db, |db| {
                        db.put(TREE, &key(n, keys), &value(round + pass as u64, 32)).expect("it is put");
                    });
                    let path = path(&db);
                    let branches = shape(&db).len() - 1;
                    let reads = db.neighbours_read() - read_before;
                    assert!(
                        reads <= branches as u64 + 1,
                        "{keys:?}: a commit of one key read {reads} pages beside its path, more than one a level"
                    );
                    assert!(
                        wrote.len() >= path,
                        "{keys:?}: a commit of one key wrote {} for a path of {path}",
                        wrote.len()
                    );
                    if wrote.len() > path {
                        *past += 1;
                        left_small[as_before] += u64::from(wrote.iter().any(|one| one.small));
                        if as_before == 1 && pass == PASSES - 1 {
                            if wrote.iter().filter(|one| one.branch).count() > branches {
                                at_branches += 1;
                            } else {
                                at_leaves += 1;
                            }
                        }
                    }
                }
                read[as_before][pass] = db.neighbours_read() - neighbours;
            }
            cut_back += db.joins_cut_back() - made_cut_back;
            small[as_before][1] = small_pages(&db);
        }
        let [now, before] = passes;
        eprintln!(
            "{rows} rows of {keys:?}: commits past their path in each pass {now:?}, by the old rule {before:?}; \
             left small {left_small:?}; neighbours read in each pass {:?}, by the old rule {:?}; \
             small pages made and after the passes {:?}, by the old rule {:?}",
            read[0], read[1], small[0], small[1]
        );
        // What is past the path in the first pass evens out a small node beside a fuller one, once.
        assert!(now[1..].iter().all(|past| *past == 0), "{keys:?}: {now:?} past the path after the first pass");
        assert_eq!(left_small[0], 0, "{keys:?}: a commit past its path left what it wrote small");
        assert!(before[PASSES - 1] > 0 && left_small[1] > 0, "{keys:?}: the old rule's waste was not seen");
        // The new rule asserts, in a build with checks, that no join writes again the pages it read; the old rule
        // counts them, and does here.
        assert!(cut_back > 0, "{keys:?}: no join by the old rule wrote again what it read");
    }
    eprintln!(
        "by the old rule the last passes wrote past their paths at branches {at_branches} times, at leaves only {at_leaves}"
    );
    assert!(at_branches > 0 && at_leaves > 0, "the old rule's waste was not seen at both");
}

/// What the change of rule does to a tree's shape, over seeded writes of values of many sizes with deletes among
/// them: after every commit the tree is no higher than by the old rule, and at the end of each run it is at most a
/// page in a hundred more, where the old rule joined three nodes into two that W8 leaves as three.
/// How often the leaves differ is said. A commit that writes past its path may leave a page small here, since a
/// split's halves each take a longer prefix than the page they were cut from.
#[test]
fn a_tree_is_no_larger_than_by_the_old_rule() {
    let (mut differed, mut commits, mut pages) = (0, 0, [0usize; 2]);
    let (mut more, mut old_cut_back) = ([0u64; 2], 0);
    for seed in 1..=4u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut dbs = [false, true].map(|as_before| made(4000, SHARING_ONE(16), as_before));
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
                            db.put(TREE, &key(*n, SHARING_ONE(16)), &value(*n, *len)).expect("it is put");
                        }
                        None => {
                            db.delete(TREE, &key(*n, SHARING_ONE(16))).expect("it is deleted");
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
        for (of_more, db) in more.iter_mut().zip(&dbs) {
            *of_more += db.joins_of_more();
        }
        old_cut_back += dbs[1].joins_cut_back();
    }
    eprintln!(
        "joins of more than two, by the new rule and the old: {more:?}; by the old, joins that wrote again what they read: {old_cut_back}"
    );
    eprintln!(
        "of {commits} commits the leaves differed from the old rule's after {differed}; pages at the ends {pages:?}"
    );
}

/// A tree that only shrinks: every second key of one of 30,000 rows deleted, a hundred to a commit. Its height and
/// its pages, against the old rule's, are said, and held to no higher and at most two pages in a hundred more: what
/// is left alone is two pages that are already as full as the cut makes them.
///
/// Here settling what a join of branches put side by side joins an entry to the one before it where the two met, at
/// least once: what joins made says where its parts met by keys, so the one taken away is gone from them, and a place
/// counted after it is not read as another entry's (the reviewer, on #391, found the places kept by count).
#[test]
fn a_tree_that_only_shrinks_is_no_larger_than_by_the_old_rule() {
    let mut settled_away = 0;
    for key_len in [16, 64] {
        let mut dbs = [false, true].map(|as_before| made(30_000, SHARING_ONE(key_len), as_before));
        for from in (0..30_000).step_by(200) {
            for db in &mut dbs {
                db.begin().expect("it begins");
                for n in (from..(from + 200).min(30_000)).step_by(2) {
                    db.delete(TREE, &key(n, SHARING_ONE(key_len))).expect("it is deleted");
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
        settled_away += dbs[0].met_settled_away();
    }
    assert!(settled_away > 0, "a place where joins met is settled away: the case is met");
}

/// A join of a page emptied and a small one after it, then of the two to the page before, which was not read: the
/// page before is read and written as it was, and the one emptied is no page of what is written, so the pages read
/// are cut back where they met. By the old rule, which joins it, it is counted as cut back; by the new rule the
/// last join is left alone, and what holds nothing is joined to what is small, as every such join is. Leaves of 64
/// rows of 55-byte values, put in order; the second cut to 33 rows, then the third emptied and the fourth cut to 32.
#[test]
fn a_join_to_the_page_before_keeps_where_what_it_joined_met() {
    let key = |n: u64| (0x1000 + n).to_be_bytes();
    for as_before in [true, false] {
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        if as_before {
            db.join_as_before();
        }
        db.begin().expect("it begins");
        db.create_tree(TREE, hardwood_kernel::tree::Layout::default()).expect("the tree is made");
        for n in 0..400 {
            db.put(TREE, &key(n), &[7; 55]).expect("it is put");
        }
        db.commit().expect("it is committed");
        assert_eq!(shape(&db)[0], [64, 64, 64, 64, 64, 64, 16], "rows put in order fill their leaves");
        db.begin().expect("it begins");
        for n in 64 + 33..128 {
            db.delete(TREE, &key(n)).expect("it is deleted");
        }
        db.commit().expect("it is committed");
        assert_eq!(shape(&db)[0], [64, 33, 64, 64, 64, 64, 16], "33 rows are not small");
        db.begin().expect("it begins");
        for n in (128..192).chain(192 + 32..256) {
            db.delete(TREE, &key(n)).expect("it is deleted");
        }
        db.commit().expect("it is committed");
        assert_eq!(shape(&db)[0], [64, 33, 32, 64, 64, 16], "{as_before}: the 32 rows are left beside the 33");
        assert_eq!(db.joins_cut_back(), u64::from(as_before), "{as_before}: the page before written as it was");
        assert_eq!(db.joins_of_more(), u64::from(as_before), "{as_before}: a join of three");
    }
}

/// Run `ops`, written one to a line as `begin`, `commit`, `put <key> <bytes>` or `delete <key>`, on a database of
/// pages of `PAGE` bytes that joins by the old rule or not, and say how many joins the old rule cut back. A value is
/// as many bytes of one value as its line says: only its length weighs. What an operation answers is not looked at.
fn run(ops: &str, as_before: bool) -> u64 {
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    if as_before {
        db.join_as_before();
    }
    for line in ops.lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let _ = match words[..] {
            ["begin"] => db.begin(),
            ["commit"] => db.commit().map(|_| ()),
            ["put", key, bytes] => {
                db.put(b"t0", key.as_bytes(), &vec![7; bytes.parse().expect("a length")]).map(|_| ())
            }
            ["delete", key] => db.delete(b"t0", key.as_bytes()).map(|_| ()),
            _ => panic!("no such operation: {line}"),
        };
    }
    db.joins_cut_back()
}

/// Two branches are weighed as the join gives them: the second's first entry under the separator its parent has for
/// it, where that entry holds nothing and the first written keeps its own key. Weighed with the separator on the first
/// written, as it once was, the pair was joined and cut back where they met. Of the night's long test (2026-12-11),
/// a deep tree's seed 1 at 65,730 operations, made small: keys of 405 bytes.
#[test]
fn two_branches_are_weighed_with_the_separator_where_the_join_puts_it() {
    let ops = include_str!("joined/seed-1.txt");
    assert!(run(ops, true) > 0, "the old rule cuts a join back: the case is met");
    assert_eq!(run(ops, false), 0);
}

/// A node joins made is weighed against every page what it was made of was read as, and not where the last two met
/// alone: a leaf of six rows, then of two, then two, was cut at six and eight, the three it was read as, with each
/// join seen as cutting back nowhere. Of the night's long test (2026-12-11), a deep tree's seed 4 at 31,011
/// operations, made small: keys of 405 bytes.
#[test]
fn a_join_of_three_is_weighed_against_every_page_it_was_read_as() {
    let ops = include_str!("joined/seed-4.txt");
    assert!(run(ops, true) > 0, "the old rule cuts a join back: the case is met");
    assert_eq!(run(ops, false), 0);
}

/// What joins made of the second of two is not weighed: it is small, so the two are cut at most once, and a cut
/// where they meet gives back the page before as it was read, whatever the second was made of. A page of 30 rows
/// and one of a value of 1,000 bytes, then one left small beside it, its join left alone, then a third cut small and
/// joined to it: the 28 rows the two make are small and the cut of all of it is where they meet. Weighed against
/// where the second's parts met as well, the join was made and the page before written again as it was. Written
/// before it was read: one leaf written by the last commit, and its shape as before it but for the third.
#[test]
fn what_joins_made_of_the_second_of_two_is_not_weighed() {
    let key = |n: u64| (0x1000 + n).to_be_bytes();
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("it begins");
    db.create_tree(TREE, hardwood_kernel::tree::Layout::default()).expect("the tree is made");
    for n in 0..400 {
        db.put(TREE, &key(n), &[7; 55]).expect("it is put");
    }
    db.commit().expect("it is committed");
    assert_eq!(shape(&db)[0], [64, 64, 64, 64, 64, 64, 16], "rows put in order fill their leaves");
    db.begin().expect("it begins");
    for n in 64 + 30..127 {
        db.delete(TREE, &key(n)).expect("it is deleted");
    }
    db.put(TREE, &key(127), &[7; 1000]).expect("it is put");
    db.commit().expect("it is committed");
    assert_eq!(shape(&db)[0], [64, 31, 64, 64, 64, 64, 16], "30 rows and a long one");
    db.begin().expect("it begins");
    for n in 128 + 20..192 {
        db.delete(TREE, &key(n)).expect("it is deleted");
    }
    db.commit().expect("it is committed");
    assert_eq!(shape(&db)[0], [64, 31, 20, 64, 64, 64, 16], "the 20 rows' join is left alone");
    let wrote = tree_pages(&mut db, |db| {
        for n in 192 + 8..256 {
            db.delete(TREE, &key(n)).expect("it is deleted");
        }
    });
    assert_eq!(shape(&db)[0], [64, 31, 28, 64, 64, 16], "the 8 rows joined to the 20");
    let leaves = wrote.iter().filter(|wrote| !wrote.branch && !wrote.catalog).count();
    assert_eq!(leaves, 1, "the page before is not written again");
}
