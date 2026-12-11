//! Keys asked for together, in order, are answered in one descent (`docs/track.md`, E4): each as a get of it alone
//! answers, and each page on their paths gone into once, however many of the keys are under it. The paths are
//! found here by reading every page of the data file, and not by the tree.

use std::collections::{BTreeMap, BTreeSet};

use hardwood_format::branch::Branch;
use hardwood_format::leaf::Leaf;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{self, At, Db, Layout};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u32 = 48_000;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// Whether a row's key goes on past what a cell holds of a key: every two hundred and eleventh.
fn long(n: u32) -> bool {
    n.is_multiple_of(211)
}

fn key(n: u32) -> Vec<u8> {
    let mut key = format!("row/{n:06}").into_bytes();
    if long(n) {
        key.extend([b'x'; 700]);
        key.extend(n.to_be_bytes());
    }
    key
}

/// The value of a row: a hundred bytes, and for every fifty-third what makes it too long for a cell.
fn value(n: u32, with: u8) -> Vec<u8> {
    let mut value = n.to_be_bytes().to_vec();
    value.extend(vec![with; if n.is_multiple_of(53) { 3_000 } else { 96 }]);
    value
}

/// A database of one tree, the even rows, and a hold of it.
fn made(machine: &Machine) -> (Hold<Process>, Rows) {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let rows: Rows = (0..ROWS).step_by(2).map(|n| (key(n), value(n, 7))).collect();
    hold.transact(|db| {
        db.create_tree(b"t", Layout::default())?;
        db.create_tree(b"empty", Layout::default())?;
        rows.iter().try_for_each(|(key, value)| db.put(b"t", key, value).map(|_| ()))
    })
    .expect("it is committed");
    (hold, rows)
}

/// The keys of the rows numbered so, in order.
fn keys(rows: impl Iterator<Item = u32>) -> Vec<Vec<u8>> {
    let mut keys: Vec<Vec<u8>> = rows.map(key).collect();
    keys.sort();
    keys
}

/// Lists of keys in order: every key there is and every one between two, some of each, runs of neighbours, keys far
/// from one another, keys given twice, keys before every row and after, the empty key, one key, and none.
fn lists() -> Vec<(&'static str, Vec<Vec<u8>>)> {
    let twice = keys([10, 10, 11, 11, 4_000, 4_000, 4_220, 4_220].into_iter());
    let mut ends = vec![Vec::new(), b"a".to_vec(), key(0), key(ROWS - 2), key(ROWS + 5), b"z".to_vec()];
    ends.sort();
    vec![
        ("every key", keys(0..ROWS)),
        ("every seventh", keys((0..ROWS).step_by(7))),
        ("neighbours", keys([0, 5_000, 20_000, ROWS - 160].into_iter().flat_map(|from| from..from + 150))),
        ("far from one another", keys((0..450).map(|n| (n * 7_919 + 13) % ROWS))),
        ("given twice", twice),
        ("the ends", ends),
        ("one that is there", keys([4_002].into_iter())),
        ("one that is not", keys([4_003].into_iter())),
        ("one that goes on elsewhere", keys([4_220].into_iter())),
        ("none", Vec::new()),
    ]
}

/// `keys` asked of `name` together, each answer held to `rows`: every key answered once, in the keys' order.
fn asked<F: File>(db: &mut Db<F>, at: At, name: &[u8], rows: &Rows, keys: &[Vec<u8>]) -> Result<(), tree::Error> {
    let mut next = 0;
    db.get_many_with(at, name, keys, &mut |nth, value| {
        assert_eq!(nth, next, "the keys are answered in their order, each once");
        assert_eq!(value, rows.get(&keys[nth]).map(Vec::as_slice), "key {nth} of {}", keys.len());
        next += 1;
    })?;
    assert_eq!(next, keys.len(), "every key is answered");
    Ok(())
}

/// Keys asked for together are answered as each alone is: by a reader that holds its commit, before it has read a
/// page and after it has read them all and keeps few of them, so that a leaf with one key of the list is read by
/// parts; by the hold's own tree; and of a tree that has no rows and of one that is not there.
#[test]
fn keys_asked_for_together_are_answered_as_each_alone_is() {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let nothing = Rows::new();
    let mut reader = hold.read().expect("it begins");
    for pass in 0..3 {
        for (name, keys) in lists() {
            reader
                .read(|tree| {
                    asked(tree, At::Newest, b"t", &rows, &keys)?;
                    asked(tree, At::Newest, b"empty", &nothing, &keys)?;
                    asked(tree, At::Newest, b"no such tree", &nothing, &keys)
                })
                .unwrap_or_else(|error| panic!("{name}, pass {pass}: {error:?}"));
        }
    }
    drop(reader);
    for (name, keys) in lists() {
        asked(hold.tree(), At::Newest, b"t", &rows, &keys).unwrap_or_else(|error| panic!("{name}: {error:?}"));
    }
}

/// Inside a write that has changed rows, keys asked for together are answered as the write has them: of leaves and
/// branches it holds in memory, and of the pages under them it has not changed. A write holds a leaf it changes as
/// its page's bytes, and as rows where a build that checks itself is told to: both are asked.
#[test]
fn keys_asked_for_together_inside_a_write_are_answered_as_the_write_has_them() {
    for by_rows in [false, cfg!(debug_assertions)] {
        let machine = Machine::new();
        let (mut hold, mut rows) = made(&machine);
        hold.transact(|db| {
            #[cfg(debug_assertions)]
            db.write_by_rows(by_rows);
            for n in [400, 401, 4_220, 4_221, 20_001, ROWS - 2, ROWS + 5, 0] {
                db.put(b"t", &key(n), &value(n, 9))?;
                rows.insert(key(n), value(n, 9));
            }
            for n in [2, 4_002, 5_908, 20_034] {
                db.delete(b"t", &key(n))?;
                rows.remove(&key(n));
            }
            db.put(b"empty", b"a", b"row")?;
            let other: Rows = [(b"a".to_vec(), b"row".to_vec())].into();
            // Under a branch the write holds in memory, keys of pages it has not changed go into each of those
            // once: forty neighbours lie in two leaves or three, far from any row changed.
            let neighbours = keys((30_000..30_080).step_by(2));
            let before = db.pages_searched();
            asked(db, At::Writing, b"t", &rows, &neighbours)?;
            let into = db.pages_searched() - before;
            assert!((1..=4).contains(&into), "{into} pages gone into for forty neighbours, by rows {by_rows}");
            for (name, keys) in lists() {
                asked(db, At::Writing, b"t", &rows, &keys)
                    .unwrap_or_else(|error| panic!("{name}, by rows {by_rows}: {error:?}"));
                asked(db, At::Writing, b"empty", &other, &keys)
                    .unwrap_or_else(|error| panic!("{name}, by rows {by_rows}: {error:?}"));
            }
            #[cfg(debug_assertions)]
            db.write_by_rows(false);
            Ok(())
        })
        .expect("it is committed");
        for (name, keys) in lists() {
            asked(hold.tree(), At::Newest, b"t", &rows, &keys).unwrap_or_else(|error| panic!("{name}: {error:?}"));
        }
    }
}

/// Where each key that lies whole in a leaf of the data file is, and each page's parent: the leaf that has the key,
/// and the branch that has a page as a child. Every page of the file is read for it, and the tree is not asked.
struct Pages {
    leaf_of: BTreeMap<Vec<u8>, u64>,
    parent: BTreeMap<u64, u64>,
}

impl Pages {
    fn of(data: &[u8]) -> Pages {
        let (mut leaf_of, mut parent) = (BTreeMap::new(), BTreeMap::new());
        for (number, page) in data.chunks(PAGE as usize).enumerate() {
            if let Ok(leaf) = Leaf::open(page) {
                for nth in 0..leaf.len() {
                    let cell = leaf.cell(nth).expect("a leaf the writer wrote");
                    assert!(leaf_of.insert([leaf.prefix(), cell.key.here].concat(), number as u64).is_none());
                }
            } else if let Ok(branch) = Branch::open(page) {
                for nth in 0..branch.len() {
                    let child = branch.entry(nth).expect("a branch the writer wrote").child.page.get();
                    assert!(parent.insert(child, number as u64).is_none(), "page {child} is under two branches");
                }
            }
        }
        Pages { leaf_of, parent }
    }

    /// The leaf that has `key`, a key that is there and lies whole in its leaf.
    fn leaf(&self, key: &[u8]) -> u64 {
        *self.leaf_of.get(key).expect("the key is whole in a leaf")
    }

    /// The pages on the paths to `keys`: the leaf that has each, the branch over it, and so on up to a page no
    /// branch has.
    fn paths(&self, keys: &[Vec<u8>]) -> BTreeSet<u64> {
        let mut on = BTreeSet::new();
        for key in keys {
            let mut page = self.leaf(key);
            on.insert(page);
            while let Some(above) = self.parent.get(&page) {
                page = *above;
                on.insert(page);
            }
        }
        on
    }
}

/// Lists of keys that are there and lie whole in their leaves: one, those of one leaf, runs of neighbours, keys far
/// from one another, and every one.
fn whole_lists(pages: &Pages) -> Vec<(&'static str, Vec<Vec<u8>>)> {
    let there = |n: &u32| n.is_multiple_of(2) && !long(*n);
    let leaf = pages.leaf(&key(2_002));
    let in_one_leaf: Vec<_> = keys((0..ROWS).filter(there)).into_iter().filter(|key| pages.leaf(key) == leaf).collect();
    vec![
        ("one", keys([2_002].into_iter())),
        ("those of one leaf", in_one_leaf),
        ("neighbours", keys((1_000..1_300).filter(there))),
        ("far from one another", keys((0..450).map(|n| (n * 7_919 + 13) % ROWS).filter(there))),
        ("every one", keys((0..ROWS).filter(there))),
    ]
}

/// The count E4 is for. A get goes into each page of its path, so as many gets as there are keys go into the tree's
/// height of pages a key. Keys asked for together go into each page on their paths once: those of one leaf into as
/// many pages as the tree is high, however many they are, and every key of the tree into each of its pages once.
#[test]
fn keys_asked_for_together_go_into_each_page_on_their_paths_once() {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let pages = Pages::of(&machine.bytes(Name::Data).expect("it is there"));
    let height = pages.paths(&[key(2_002)]).len() as u64;
    assert!(height >= 3, "a tree of {height} levels");
    let mut reader = hold.read().expect("it begins");
    // The tree is found in the catalog once, which is a get of the catalog's own pages.
    reader.read(|tree| tree.get(At::Newest, b"t", &key(2)).map(|_| ())).expect("it reads");
    for (name, keys) in whole_lists(&pages) {
        let on = pages.paths(&keys).len() as u64;
        let (together, alone) = reader
            .read(|tree| {
                let before = tree.pages_searched();
                asked(tree, At::Newest, b"t", &rows, &keys)?;
                let together = tree.pages_searched() - before;
                for key in &keys {
                    assert_eq!(tree.get(At::Newest, b"t", key)?.as_ref(), rows.get(key));
                }
                Ok((together, tree.pages_searched() - before - together))
            })
            .expect("it reads");
        assert_eq!(alone, keys.len() as u64 * height, "{name}: a get goes into each page of its path");
        assert_eq!(together, on, "{name}: {} keys, {on} pages on their paths", keys.len());
        match name {
            "those of one leaf" => assert!(keys.len() > 20 && on == height, "{} keys on {on} pages", keys.len()),
            "neighbours" => assert!(on < height + 8, "{} keys on {on} pages", keys.len()),
            "far from one another" => assert!(on > keys.len() as u64, "{} keys on {on} pages", keys.len()),
            _ => {}
        }
    }
}

/// Of the keys of a list that lie in one leaf, each is looked for from the cell after the one the key before it was
/// found at, or from the cell it would have been at. Keys that are a leaf's cells one after another look at one cell
/// each, where a search of the leaf for each looks at as many as its count has bits; a key that goes on elsewhere
/// lies between two of them once a leaf, and costs the key after it two looks more. A key given again looks at
/// nothing. Keys that are not there, each between two cells one after another, look at two or three each.
#[test]
fn keys_of_one_leaf_are_looked_for_from_where_the_last_was() {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let pages = Pages::of(&machine.bytes(Name::Data).expect("it is there"));
    let mut lists = whole_lists(&pages);
    let twice: Vec<Vec<u8>> = lists[1].1.iter().flat_map(|key| [key.clone(), key.clone()]).collect();
    lists.push(("those of one leaf, each twice", twice));
    lists.push(("neighbours that are not there", keys((1_001..1_121).step_by(2))));
    let mut reader = hold.read().expect("it begins");
    for (name, keys) in lists {
        let looked = reader
            .read(|tree| {
                let before = tree.cells_looked_at();
                asked(tree, At::Newest, b"t", &rows, &keys)?;
                Ok(tree.cells_looked_at() - before)
            })
            .expect("it reads");
        let count = keys.len() as u64;
        match name {
            "one" => assert_eq!(looked, 0, "a key alone in its leaf is got as a get gets it"),
            "those of one leaf" => assert!((count..=count + 2).contains(&looked), "{looked} looks for {count} keys"),
            "those of one leaf, each twice" => {
                assert!((count / 2..=count / 2 + 2).contains(&looked), "{looked} looks for {count} keys, each twice");
            }
            "neighbours" | "every one" => {
                assert!(
                    looked >= count / 2 && looked <= count + count / 50 + 8,
                    "{name}: {looked} looks, {count} keys"
                );
            }
            // The cell a key would have been at is before the key after it, which would go one cell on: a look at
            // it, one two on, and one between.
            "neighbours that are not there" => {
                assert!((2 * count..=3 * count + 8).contains(&looked), "{looked} looks for {count} keys");
            }
            _ => assert!(looked <= 2 * count, "{name}: {looked} looks for {count} keys"),
        }
    }
}

/// What a reader that has read every page, and keeps few of them, copies out of the file for a list of keys:
/// pages whole, and bytes in all.
fn copied(list: usize, together: bool) -> (u64, u64) {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let keys = whole_lists(&Pages::of(&machine.bytes(Name::Data).expect("it is there"))).swap_remove(list).1;
    let mut reader = hold.read().expect("it begins");
    reader
        .read(|tree| {
            for key in rows.keys() {
                assert_eq!(tree.get(At::Newest, b"t", key)?.as_ref(), rows.get(key));
            }
            let (pages, bytes) = (tree.store().pages_read(), tree.store().bytes_copied());
            if together {
                asked(tree, At::Newest, b"t", &rows, &keys)?;
            } else {
                for key in &keys {
                    assert_eq!(tree.get(At::Newest, b"t", key)?.as_ref(), rows.get(key));
                }
            }
            Ok((tree.store().pages_read() - pages, tree.store().bytes_copied() - bytes))
        })
        .expect("it reads")
}

/// Keys asked for together copy no more out of the file than as many gets by a reader in the same state: no more
/// pages whole, and no more bytes. A leaf with one key of the list is read as a get reads it, by parts where it is
/// held and not kept; a leaf with several is read whole once, where the second get of it reads it whole.
#[test]
fn keys_asked_for_together_copy_no_more_out_of_the_file_than_as_many_gets() {
    for (list, name) in
        ["one", "those of one leaf", "neighbours", "far from one another", "every one"].iter().enumerate()
    {
        let (together, alone) = (copied(list, true), copied(list, false));
        assert!(together.0 <= alone.0, "{name}: {together:?} together, {alone:?} alone");
        assert!(together.1 <= alone.1, "{name}: {together:?} together, {alone:?} alone");
        // A leaf read for one key is not copied whole: of keys far from one another, most leaves are read by parts.
        if *name == "far from one another" {
            assert!(together.1 < 300 * 1_000, "{name}: {together:?} together");
        }
    }
}

/// Keys that are not in order are refused, and not sorted: no key is answered and no page gone into.
#[test]
fn keys_not_in_order_are_refused_and_no_page_is_gone_into() {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let mut reader = hold.read().expect("it begins");
    reader
        .read(|tree| {
            assert_eq!(tree.get(At::Newest, b"t", &key(2))?.as_ref(), rows.get(&key(2)));
            for keys in [vec![key(4), key(2)], vec![key(2), key(4), key(6), key(5)], vec![key(2), Vec::new()]] {
                for name in [&b"t"[..], b"empty", b"no such tree"] {
                    let before = (tree.pages_searched(), tree.store().pages_read(), tree.store().bytes_copied());
                    let refused =
                        tree.get_many_with(At::Newest, name, &keys, &mut |nth, _| panic!("key {nth} answered"));
                    assert!(matches!(refused, Err(tree::Error::OutOfOrder)), "{refused:?}");
                    let after = (tree.pages_searched(), tree.store().pages_read(), tree.store().bytes_copied());
                    assert_eq!(before, after);
                }
            }
            Ok(())
        })
        .expect("it reads");
}
