//! The tree over the simulated file, against an ordered map: what is read is what was put, at every commit and
//! in the write that is open, through leaves and branches that split.

use crate::chain;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use hardwood_format::seq::Seq;
use hardwood_kernel::store;
use hardwood_kernel::system::Fault;
use hardwood_kernel::tree::{At, Db, Error, Field, Layout, Range, lift};
use hardwood_sim::{Refusing, Sim};

const WHICH: [u8; 16] = *b"a database's own";

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn made(file: Sim) -> Db<Sim> {
    Db::create(file, 4096, WHICH).expect("an empty file takes a database")
}

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    /// A key from a space of `keys`, under one of a few starts; one in forty is long, some past a page.
    fn key(&mut self, keys: u64) -> Vec<u8> {
        let number = format!("{:06}", self.below(keys));
        if self.below(40) == 0 {
            let shared = [300, 700, 5000][self.below(3) as usize];
            return [vec![b'L'; shared], number.into_bytes()].concat();
        }
        let start: &[u8] = [&b""[..], b"k", b"key/", b"key/long/prefix/"][self.below(4) as usize];
        [start, number.as_bytes()].concat()
    }

    /// A value of up to `most` bytes; one in fifty is too big for a cell.
    fn value(&mut self, most: u64) -> Vec<u8> {
        let len = if self.below(50) == 0 { 1100 + self.below(9000) } else { self.below(most + 1) };
        (0..len).map(|_| self.below(256) as u8).collect()
    }

    fn range(&mut self, keys: u64) -> Range {
        let bound = |drawn: &mut Drawn| match drawn.below(4) {
            0 => Bound::Unbounded,
            1 | 2 => Bound::Included(drawn.key(keys)),
            _ => Bound::Excluded(drawn.key(keys)),
        };
        (bound(self), bound(self))
    }
}

fn within(rows: &Rows, range: &Range) -> Vec<(Vec<u8>, Vec<u8>)> {
    let after = |key: &Vec<u8>| match &range.0 {
        Bound::Included(start) => key >= start,
        Bound::Excluded(start) => key > start,
        Bound::Unbounded => true,
    };
    let before = |key: &Vec<u8>| match &range.1 {
        Bound::Included(end) => key <= end,
        Bound::Excluded(end) => key < end,
        Bound::Unbounded => true,
    };
    rows.iter().filter(|(key, _)| after(key) && before(key)).map(|(key, value)| (key.clone(), value.clone())).collect()
}

/// Everything a read can see of one tree, held to what the map has.
fn same(db: &mut Db<Sim>, at: At, tree: &[u8], rows: &Rows, drawn: &mut Drawn, keys: u64, said: &str) {
    let all = (Bound::Unbounded, Bound::Unbounded);
    let read = db.scan(at, tree, &all, false, usize::MAX).expect("it is read");
    assert!(read == within(rows, &all), "{said}: every row of {tree:?} at {at:?}");
    assert_eq!(db.count(at, tree, &all), Ok(rows.len() as u64), "{said}: the count of {tree:?}");
    for _ in 0..12 {
        let range = drawn.range(keys);
        let expected = within(rows, &range);
        assert_eq!(db.count(at, tree, &range), Ok(expected.len() as u64), "{said}: a count over {range:?}");
        let limit = drawn.below(6) as usize;
        let forward = db.scan(at, tree, &range, false, limit).expect("it is read");
        assert!(forward == expected.iter().take(limit).cloned().collect::<Vec<_>>(), "{said}: a scan of {range:?}");
        let backward = db.scan(at, tree, &range, true, limit).expect("it is read");
        assert!(backward == expected.iter().rev().take(limit).cloned().collect::<Vec<_>>(), "{said}: backward");
        let key = drawn.key(keys);
        assert_eq!(db.get(at, tree, &key).expect("it is read"), rows.get(&key).cloned(), "{said}: a get");
    }
}

/// Puts and deletes drawn from a seed into two trees, committed every so often, with every commit's trees read
/// back at the end: small rows and many of them, so the leaves split and then the branches.
#[test]
fn what_is_read_is_what_was_put_at_every_commit_and_in_the_open_write() {
    for (seed, keys, most, steps) in [(1u64, 300, 40, 2_000), (2, 20_000, 900, 6_000), (3, 50_000, 60, 12_000)] {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = made(Sim::new());
        let trees: [&[u8]; 2] = [b"a", b"b"];
        let mut now: [Rows; 2] = [Rows::new(), Rows::new()];
        let mut there = [false; 2];
        let (mut cut, mut cut_most, mut swaps, mut drops) = (0, 0, 0, 0);
        let mut commits: Vec<[Rows; 2]> = vec![now.clone()];
        let mut handles = vec![db.hold()];
        db.begin().expect("no write is open");
        for step in 0..steps {
            let said = format!("seed {seed}, step {step}");
            let which = drawn.below(2) as usize;
            let key = drawn.key(keys);
            let rare = drawn.below(60);
            if rare == 0 {
                // A range between two keys drawn apart is a good part of the tree: whole pages of it go unread.
                let range = drawn.range(keys);
                let gone = within(&now[which], &range);
                assert_eq!(db.delete_range(trees[which], &range), Ok(gone.len() as u64), "{said}: a range deleted");
                gone.iter().for_each(|(key, _)| drop(now[which].remove(key)));
                (cut, cut_most) = (cut + 1, cut_most.max(gone.len()));
            } else if rare == 1 {
                let swapped = db.swap(trees[0], trees[1]);
                assert_eq!(swapped, if there[0] && there[1] { Ok(()) } else { Err(Error::NoSuchTree) }, "{said}");
                if swapped.is_ok() {
                    now.swap(0, 1);
                    swaps += 1;
                }
            } else if rare == 2 && step > steps / 2 {
                assert_eq!(db.drop_tree(trees[which]), Ok(there[which]), "{said}: a tree dropped");
                (there[which], drops) = (false, drops + 1);
                now[which].clear();
            } else if drawn.below(4) == 0 {
                let was = db.delete(trees[which], &key).expect("a write is open");
                assert_eq!(was, now[which].remove(&key).is_some(), "{said}: whether what was deleted was there");
            } else {
                let value = drawn.value(most);
                let was = db.put(trees[which], &key, &value).expect("a write is open");
                assert_eq!(was, now[which].insert(key, value).is_some(), "{said}: whether what was put was there");
                there[which] = true;
            }
            if drawn.below(steps / 12) == 0 {
                same(&mut db, At::Writing, trees[which], &now[which], &mut drawn, keys, &said);
                assert_eq!(db.commit(), Ok(commits.len() as u64), "{said}");
                commits.push(now.clone());
                handles.push(db.hold());
                same(&mut db, At::Newest, trees[which], &now[which], &mut drawn, keys, &said);
                db.begin().expect("no write is open");
            }
        }
        db.abort().expect("a write is open");
        assert!(commits.len() > 6, "seed {seed}: {} commits", commits.len());
        assert!(cut > 10 && swaps > 3 && drops > 0, "seed {seed}: {cut} ranges, {swaps} swaps, {drops} drops");
        assert!(cut_most > 100, "seed {seed}: the largest range deleted held {cut_most}");
        for (number, rows) in commits.iter().enumerate() {
            for which in 0..2 {
                let said = format!("seed {seed}, commit {number}");
                same(&mut db, At::Held(handles[number]), trees[which], &rows[which], &mut drawn, keys, &said);
            }
        }
        let newest = commits.last().expect("there is one");
        let named: Vec<Vec<u8>> = (0..2)
            .filter(|which| commits.iter().any(|rows| !rows[*which].is_empty()))
            .map(|which| trees[which].to_vec())
            .collect();
        assert!(db.trees(At::Newest).expect("it is read").len() <= 2 && !named.is_empty());
        eprintln!("tree: seed {seed}: {} and {} rows in {} pages", newest[0].len(), newest[1].len(), db.store().end());
    }
}

#[test]
fn a_tree_is_there_once_something_is_put_into_it_and_reads_of_one_that_is_not_are_of_nothing() {
    let mut db = made(Sim::new());
    let all = (Bound::Unbounded, Bound::Unbounded);
    assert_eq!(db.trees(At::Newest), Ok(vec![]));
    assert_eq!(db.get(At::Newest, b"t", b"k"), Ok(None));
    assert_eq!(db.count(At::Newest, b"t", &all), Ok(0));
    assert_eq!(db.put(b"t", b"k", b"v"), Err(Error::NoWrite));
    assert_eq!(db.get(At::Writing, b"t", b"k"), Err(Error::NoWrite));
    assert_eq!(db.commit(), Err(Error::NoWrite));
    assert_eq!(db.get(At::Held(1), b"t", b"k"), Err(Error::NoSuchHold));
    let empty = db.hold();
    assert_eq!((empty, db.let_go(7)), (1, Err(Error::NoSuchHold)));
    db.begin().expect("no write is open");
    assert_eq!(db.begin(), Err(Error::WriteOpen));
    // A delete of nothing makes no tree, and a put does. An empty key is a key.
    assert_eq!(db.delete(b"gone", b"k"), Ok(false));
    assert_eq!(db.put(b"t", b"", b"under no bytes"), Ok(false));
    assert_eq!(db.put(b"t", b"", b"again"), Ok(true));
    assert_eq!(db.trees(At::Writing), Ok(vec![b"t".to_vec()]));
    assert_eq!(db.trees(At::Newest), Ok(vec![]));
    // What is not there is put, what is there is left, and what is there is changed only from what it is.
    assert_eq!(db.insert_if_absent(b"t", b"new", b"1"), Ok(true));
    assert_eq!(db.insert_if_absent(b"t", b"new", b"2"), Ok(false));
    assert_eq!(db.compare_and_put(b"t", b"new", Some(b"2"), Some(b"3")), Ok(false));
    assert_eq!(db.compare_and_put(b"t", b"new", Some(b"1"), None), Ok(true));
    assert_eq!(db.compare_and_put(b"none", b"k", None, None), Ok(true));
    assert_eq!(db.trees(At::Writing), Ok(vec![b"t".to_vec()]));
    assert_eq!(db.commit(), Ok(1));
    let first = db.hold();
    assert_eq!(db.get(At::Newest, b"t", b""), Ok(Some(b"again".to_vec())));
    assert_eq!(db.get(At::Held(empty), b"t", b""), Ok(None));
    // Emptied, the tree stays.
    db.begin().expect("no write is open");
    assert_eq!(db.delete(b"t", b""), Ok(true));
    assert_eq!(db.commit(), Ok(2));
    assert_eq!((db.trees(At::Newest), db.count(At::Newest, b"t", &all)), (Ok(vec![b"t".to_vec()]), Ok(0)));
    assert_eq!(db.count(At::Held(first), b"t", &all), Ok(1));
    // Let go, a commit is not read, though its pages are still there.
    assert_eq!((db.let_go(first), db.count(At::Held(first), b"t", &all)), (Ok(()), Err(Error::NoSuchHold)));
    // A commit says where it begins, for something that reads the file without the kernel.
    assert_eq!(db.root(At::Held(empty)), Ok(None));
    let root = db.root(At::Newest).expect("it is read").expect("it has a tree");
    assert_eq!((root.height, root.child.count), (1, 1));
    assert!(root.child.page.get() > 0 && root.child.page.get() < db.store().end());
    // A write given up leaves nothing.
    db.begin().expect("no write is open");
    db.put(b"u", b"k", b"v").expect("a write is open");
    db.abort().expect("a write is open");
    assert_eq!(db.trees(At::Newest), Ok(vec![b"t".to_vec()]));
}

#[test]
fn the_same_key_and_value_cut_at_another_place_is_another_row() {
    assert_ne!(lift(b"ab", b"c"), lift(b"a", b"bc"));
    assert_ne!(lift(b"", b"a"), lift(b"a", b""));
    assert_eq!(lift(b"a", b"b"), lift(b"a", b"b"));
}

/// Every kind of call the system gets refused one time in a hundred and twenty: often enough that most commits are
/// refused somewhere, and seldom enough that a commit made again gets through. A put or a commit that is refused
/// has changed nothing and is made again; what is read at the end is what a database over a system that refuses nothing has.
#[test]
fn a_commit_the_system_refuses_is_made_again_and_nothing_is_lost() {
    // The most times running the system is let refuse a call before the test fails, and not for ever if a change
    // makes every call refused. The refusals are drawn by seed: the most any seed here draws running is 7, of a
    // commit.
    const TRIES: u32 = 64;
    for seed in 1..=12u64 {
        let mut tries = 0;
        let mut db = loop {
            assert!(tries < u64::from(TRIES), "seed {seed}: making the database was refused {TRIES} times running");
            match Db::create(Sim::refusing(Refusing::every_call(seed + 1000 * tries, 120)), 4096, WHICH) {
                Ok(db) => break db,
                Err(Error::Store(store::Error::System(_))) => tries += 1,
                Err(other) => panic!("seed {seed}: {other:?}"),
            }
        };
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut rows = Rows::new();
        let mut refusals = 0;
        let refused = |error: &Error| matches!(error, Error::Store(store::Error::System(Fault::Io(_) | Fault::Full)));
        db.begin().expect("no write is open");
        for step in 0..1500 {
            let (key, value) = (drawn.key(2000), drawn.value(300));
            let mut tried = 0;
            loop {
                assert!(tried < TRIES, "seed {seed}, step {step}: a put was refused {TRIES} times running");
                tried += 1;
                match db.put(b"t", &key, &value) {
                    Ok(was) => break assert_eq!(was, rows.contains_key(&key), "seed {seed}, step {step}"),
                    Err(error) if refused(&error) => refusals += 1,
                    Err(other) => panic!("seed {seed}, step {step}: {other:?}"),
                }
            }
            rows.insert(key, value);
            if step % 100 == 99 {
                let mut tried = 0;
                loop {
                    assert!(tried < TRIES, "seed {seed}, step {step}: a commit was refused {TRIES} times running");
                    tried += 1;
                    match db.commit() {
                        Ok(_) => break,
                        Err(error) if refused(&error) => refusals += 1,
                        Err(other) => panic!("seed {seed}, step {step}: {other:?}"),
                    }
                }
                db.begin().expect("no write is open");
            }
        }
        db.store_mut().file_mut().refuse_no_more();
        let all = (Bound::Unbounded, Bound::Unbounded);
        let read = db.scan(At::Newest, b"t", &all, false, usize::MAX).expect("it is read");
        assert!(read == within(&rows, &all), "seed {seed}: what is read at the end");
        assert!(!db.store().is_poisoned() && refusals > 2, "seed {seed}: {refusals} refusals");
    }
}

#[test]
fn trees_are_made_with_a_layout_named_again_and_taken_away() {
    let mut db = made(Sim::new());
    let summed = Layout { sum: Some(Field { at: 2, width: 4 }), least_and_greatest: None };
    assert_eq!(db.create_tree(b"t", summed), Err(Error::NoWrite));
    db.begin().expect("no write is open");
    let wide = Layout { sum: Some(Field { at: 0, width: 9 }), least_and_greatest: None };
    assert_eq!(db.create_tree(b"t", wide), Err(Error::FieldUnsound));
    assert_eq!(db.create_tree(b"t", summed), Ok(()));
    assert_eq!(db.create_tree(b"t", wide), Err(Error::TreeThere));
    // A value too short for the field the tree sums is refused, and nothing is put.
    assert_eq!(db.put(b"t", b"k", b"12345"), Err(Error::ValueLacksField));
    assert_eq!(db.put(b"t", b"k", b"123456"), Ok(false));
    assert_eq!(db.compare_and_put(b"t", b"k", Some(b"123456"), Some(b"1")), Err(Error::ValueLacksField));
    assert_eq!(db.get(At::Writing, b"t", b"k"), Ok(Some(b"123456".to_vec())));
    assert_eq!(db.commit(), Ok(1));
    // The layout is the tree's across a commit, and goes with it to another name and in a swap.
    db.begin().expect("no write is open");
    assert_eq!(db.put(b"t", b"j", b"short"), Err(Error::ValueLacksField));
    assert_eq!(db.rename(b"none", b"u"), Err(Error::NoSuchTree));
    assert_eq!(db.rename(b"t", b"t"), Err(Error::TreeThere));
    assert_eq!(db.rename(b"t", b"u"), Ok(()));
    assert_eq!(db.trees(At::Writing), Ok(vec![b"u".to_vec()]));
    assert_eq!(db.put(b"u", b"j", b"short"), Err(Error::ValueLacksField));
    assert_eq!(db.put(b"t", b"j", b"short"), Ok(false));
    assert_eq!(db.swap(b"t", b"u"), Ok(()));
    assert_eq!(db.get(At::Writing, b"u", b"j"), Ok(Some(b"short".to_vec())));
    assert_eq!(db.put(b"t", b"j", b"short"), Err(Error::ValueLacksField));
    assert_eq!(db.swap(b"t", b"gone"), Err(Error::NoSuchTree));
    assert_eq!(db.commit(), Ok(2));
    assert_eq!(db.trees(At::Newest), Ok(vec![b"t".to_vec(), b"u".to_vec()]));
    assert_eq!(db.get(At::Newest, b"t", b"k"), Ok(Some(b"123456".to_vec())));
    // Taken away, it is gone at the next commit and there at the one before; and its name is free.
    let held = db.hold();
    db.begin().expect("no write is open");
    assert_eq!((db.drop_tree(b"t"), db.drop_tree(b"t")), (Ok(true), Ok(false)));
    assert_eq!(db.get(At::Writing, b"t", b"k"), Ok(None));
    assert_eq!(db.put(b"t", b"j", b"short"), Ok(false));
    assert_eq!(db.drop_tree(b"t"), Ok(true));
    assert_eq!(db.commit(), Ok(3));
    assert_eq!(db.trees(At::Newest), Ok(vec![b"u".to_vec()]));
    assert_eq!(db.get(At::Held(held), b"t", b"k"), Ok(Some(b"123456".to_vec())));
}

/// A tree of three levels cut down to a handful of rows by one delete of a range, and then to none: what is
/// read is what is left at each, the tree is still there, and what is put into it afterwards is found.
#[test]
fn a_tree_cut_down_to_a_few_rows_and_to_none_is_read_as_what_is_left() {
    let mut db = made(Sim::new());
    let key = |n: u32| format!("row/{n:08}").into_bytes();
    db.begin().expect("no write is open");
    for n in 0..4000 {
        db.put(b"t", &key(n), &[n as u8; 700]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert!(db.store().end() > 800, "{} pages", db.store().end());
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.begin().expect("no write is open");
    let middle = (Bound::Excluded(key(2)), Bound::Excluded(key(3997)));
    let reads = db.store().file().asked(hardwood_sim::Call::CopyOut).0;
    assert_eq!(db.delete_range(b"t", &middle), Ok(3994));
    // Nearly all of it went as whole pages that were not read: the two ends of the range are what was.
    let read = db.store().file().asked(hardwood_sim::Call::CopyOut).0 - reads;
    assert!(read < 40, "{read} pages read to delete 3994 rows");
    let left = [key(0), key(1), key(2), key(3997), key(3998), key(3999)];
    for at in [At::Writing, At::Newest] {
        if at == At::Newest {
            db.commit().expect("it is committed");
        }
        let rows = db.scan(at, b"t", &all, false, usize::MAX).expect("it is read");
        assert!(rows.iter().map(|(key, _)| key.clone()).eq(left.iter().cloned()), "at {at:?}");
        assert_eq!(db.count(at, b"t", &all), Ok(6));
    }
    db.begin().expect("no write is open");
    assert_eq!(db.delete_range(b"t", &all), Ok(6));
    assert_eq!(db.put(b"t", b"again", b"1"), Ok(false));
    db.commit().expect("it is committed");
    assert_eq!(db.scan(At::Newest, b"t", &all, false, 9), Ok(vec![(b"again".to_vec(), b"1".to_vec())]));
}

/// A tree that sums four bytes of each value and orders by another three, against the same of an ordered map:
/// sums, the least and the greatest over drawn ranges, how many keys come before a key, the key at a place, and
/// the content hash, in the open write and at each commit, through puts, deletes and deletes of ranges.
#[test]
fn what_a_tree_sums_and_counts_is_what_its_rows_come_to() {
    let layout = Layout { sum: Some(Field { at: 1, width: 4 }), least_and_greatest: Some(Field { at: 6, width: 3 }) };
    let number = |bytes: &[u8]| bytes.iter().fold(0u128, |number, byte| (number << 8) | u128::from(*byte));
    for (seed, keys, steps) in [(1u64, 400, 3_000), (2, 30_000, 9_000)] {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = made(Sim::new());
        let mut rows = Rows::new();
        db.begin().expect("no write is open");
        db.create_tree(b"t", layout).expect("it is not there");
        let (mut asked, mut most) = (0, 0);
        for step in 0..steps {
            let said = format!("seed {seed}, step {step}");
            let key = drawn.key(keys);
            most = most.max(rows.len());
            match drawn.below(30) {
                0 => {
                    let range = drawn.range(keys);
                    let gone = within(&rows, &range);
                    assert_eq!(db.delete_range(b"t", &range), Ok(gone.len() as u64), "{said}");
                    gone.iter().for_each(|(key, _)| drop(rows.remove(key)));
                }
                1..=6 => assert_eq!(db.delete(b"t", &key), Ok(rows.remove(&key).is_some()), "{said}"),
                _ => {
                    let value: Vec<u8> = (0..9 + drawn.below(300)).map(|_| drawn.below(256) as u8).collect();
                    assert_eq!(db.put(b"t", &key, &value), Ok(rows.insert(key, value).is_some()), "{said}");
                }
            }
            if drawn.below(steps / 20) != 0 {
                continue;
            }
            for at in [At::Writing, At::Newest] {
                if at == At::Newest {
                    db.commit().expect("it is committed");
                }
                let hash = rows.iter().fold(0u128, |hash, (key, value)| hash.wrapping_add(lift(key, value)));
                assert_eq!(db.content_hash(at, b"t"), Ok(hash), "{said}: the content hash at {at:?}");
                for _ in 0..10 {
                    let range = drawn.range(keys);
                    let these = within(&rows, &range);
                    let sum = these.iter().map(|(_, value)| number(&value[1..5])).sum::<u128>();
                    assert_eq!(db.sum(at, b"t", &range), Ok(sum), "{said}: a sum over {range:?}");
                    let ordered = these.iter().map(|(_, value)| number(&value[6..9]));
                    let expected = ordered.clone().min().zip(ordered.max());
                    assert_eq!(db.least_and_greatest(at, b"t", &range), Ok(expected), "{said}: {range:?}");
                    let key = drawn.key(keys);
                    let before = rows.range::<Vec<u8>, _>(..&key).count() as u64;
                    assert_eq!(db.rank(at, b"t", &key), Ok(before), "{said}: how many come before a key");
                    let n = drawn.below(rows.len() as u64 + 3);
                    let nth = rows.iter().nth(n as usize).map(|(key, value)| (key.clone(), value.clone()));
                    assert_eq!(db.select(at, b"t", n), Ok(nth), "{said}: the key at place {n}");
                    asked += 1;
                }
            }
            db.begin().expect("no write is open");
        }
        assert!(asked > 200 && most > 150, "seed {seed}: asked {asked} times, of {most} rows at the most");
    }
}

#[test]
fn a_tree_is_asked_only_for_what_it_keeps() {
    let mut db = made(Sim::new());
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.begin().expect("no write is open");
    db.put(b"plain", b"k", b"some value").expect("a write is open");
    let summed = Layout { sum: Some(Field { at: 0, width: 8 }), least_and_greatest: None };
    db.create_tree(b"summed", summed).expect("it is not there");
    for at in [At::Writing, At::Newest] {
        if at == At::Newest {
            db.commit().expect("it is committed");
        }
        assert_eq!(db.sum(at, b"plain", &all), Err(Error::NoSuchSummary));
        assert_eq!(db.sum(at, b"none", &all), Err(Error::NoSuchSummary));
        assert_eq!(db.least_and_greatest(at, b"summed", &all), Err(Error::NoSuchSummary));
        // Of nothing, a sum is nothing, and nothing is at any place.
        assert_eq!(db.sum(at, b"summed", &all), Ok(0));
        assert_eq!((db.select(at, b"summed", 0), db.rank(at, b"summed", b"k")), (Ok(None), Ok(0)));
        assert_eq!((db.content_hash(at, b"summed"), db.content_hash(at, b"none")), (Ok(0), Ok(0)));
        assert_eq!(db.content_hash(at, b"plain"), Ok(lift(b"k", b"some value")));
    }
    // Eight bytes of all ones, many times: a sum of them is past sixty-four bits and is exact.
    db.begin().expect("no write is open");
    for n in 0..1000u32 {
        db.put(b"summed", &n.to_be_bytes(), &[0xFF; 8]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    assert_eq!(db.sum(At::Newest, b"summed", &all), Ok(1000 * u128::from(u64::MAX)));
}

/// A file that refuses the read with so many reads before it, once, and nothing else: so that an operation can
/// be stopped at each read it makes in turn.
struct StopsAt {
    file: Sim,
    reads: std::cell::Cell<u64>,
    stop: std::cell::Cell<Option<u64>>,
}

impl hardwood_kernel::system::File for StopsAt {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        let read = self.reads.get();
        self.reads.set(read + 1);
        if self.stop.get() == Some(read) {
            self.stop.set(None);
            return Err(Fault::Io(5));
        }
        self.file.copy_out(at, into)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.file.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.file.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.file.sync()
    }
}

/// Everything a read of the open write can see: the trees, and of each its rows.
fn seen<F: hardwood_kernel::system::File>(db: &mut Db<F>) -> Vec<(Vec<u8>, Rows)> {
    let all = (Bound::Unbounded, Bound::Unbounded);
    let names = db.trees(At::Writing).expect("it is read");
    let each = |name: Vec<u8>| {
        let rows = db.scan(At::Writing, &name, &all, false, usize::MAX).expect("it is read");
        (name, rows.into_iter().collect())
    };
    names.into_iter().map(each).collect()
}

/// Each operation that changes a write, stopped at each read it makes, one at a time: when it is refused,
/// everything a read of the write can see is as it was, and asked again it answers as it does when nothing
/// stops it. One tree is in the newest commit under a name too long for a page to hold, so that finding it reads
/// the file every time; the other is the write's own.
#[test]
fn an_operation_stopped_at_any_read_it_makes_has_changed_nothing_and_answers_the_same_asked_again() {
    type Asked = fn(&mut Db<StopsAt>) -> Result<String, Error>;
    let long = vec![b'n'; 1200];
    let asked: [(&str, Asked); 9] = [
        ("swap", |db| db.swap(b"mine", &[b'n'; 1200]).map(|()| String::new())),
        ("swap the other way", |db| db.swap(&[b'n'; 1200], b"mine").map(|()| String::new())),
        ("rename", |db| db.rename(&[b'n'; 1200], b"other").map(|()| String::new())),
        ("drop", |db| db.drop_tree(&[b'n'; 1200]).map(|was| format!("{was}"))),
        ("delete a range", |db| {
            let range = (Bound::Included(b"row/00000100".to_vec()), Bound::Excluded(b"row/00000900".to_vec()));
            db.delete_range(&[b'n'; 1200], &range).map(|gone| format!("{gone}"))
        }),
        ("delete", |db| db.delete(&[b'n'; 1200], b"row/00000500").map(|was| format!("{was}"))),
        ("put", |db| db.put(&[b'n'; 1200], b"row/00000500", b"another").map(|was| format!("{was}"))),
        ("compare and put", |db| {
            db.compare_and_put(&[b'n'; 1200], b"row/00000500", Some(&[7; 300]), None).map(|did| format!("{did}"))
        }),
        ("create", |db| db.create_tree(&[b'n'; 1200], Layout::default()).map(|()| String::new())),
    ];
    // A database with one tree in its newest commit and another in the write that is open. Made the same each
    // time, so that what a read can see of one is what it can of another, and the one an operation is asked of
    // has read nothing yet: every page the operation needs, it reads from the file.
    let made = |long: &[u8]| {
        let file = StopsAt { file: Sim::new(), reads: 0.into(), stop: None.into() };
        let mut db = Db::create(file, 4096, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..1000 {
            db.put(long, format!("row/{n:08}").as_bytes(), &[7; 300]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        db.create_tree(b"mine", Layout::default()).expect("it is not there");
        db.put(b"mine", b"k", b"the write's own").expect("a write is open");
        db
    };
    let before = seen(&mut made(&long));
    for (what, ask) in asked {
        let unstopped = ask(&mut made(&long));
        let mut stopped = 0;
        for stop in 0..400 {
            let mut db = made(&long);
            let reads = db.store().file().reads.get();
            db.store().file().stop.set(Some(reads + stop));
            match ask(&mut db) {
                Err(Error::Store(store::Error::System(_))) => {
                    stopped += 1;
                    assert!(seen(&mut db) == before, "{what}, stopped at its read {stop}: the write is not as it was");
                }
                // It made fewer reads than that: it has been stopped at every one.
                answered => {
                    assert_eq!(answered, unstopped, "{what}");
                    break;
                }
            }
        }
        // And stopped at each read, then asked again, it answers as it does when nothing stops it.
        for stop in 0..stopped {
            let mut db = made(&long);
            let reads = db.store().file().reads.get();
            db.store().file().stop.set(Some(reads + stop));
            assert!(ask(&mut db).is_err(), "{what}");
            assert_eq!(ask(&mut db), unstopped, "{what}, asked again after being stopped at its read {stop}");
        }
        assert!(stopped > 0 || what == "create", "{what} was never stopped");
        eprintln!("tree: {what} was stopped at each of {stopped} reads");
    }
}

/// Marks set, gone back to and taken away among every other operation, in three trees, held to a map that keeps
/// what it was at each mark: after going back, everything a read of the write can see is what it was when the
/// mark was set, and a mark that is not there is refused with nothing changed. Commits are made on the way, so
/// that what a mark shares with the write is as often pages of the file as nodes in memory.
#[test]
fn going_back_to_a_mark_is_having_what_there_was_when_it_was_set() {
    type Trees = BTreeMap<Vec<u8>, Rows>;
    for (seed, keys, most, steps) in [(1u64, 400, 40, 5_000), (2, 6_000, 300, 9_000), (3, 30_000, 60, 14_000)] {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = made(Sim::new());
        let names: [&[u8]; 3] = [b"a", b"b", b"c"];
        let mut now = Trees::new();
        let mut marks: Vec<Trees> = Vec::new();
        let (mut set, mut back, mut back_over, mut released, mut refused, mut deepest) = (0, 0, 0, 0, 0, 0);
        assert_eq!(db.savepoint(), Err(Error::NoWrite));
        assert_eq!(db.rollback(1), Err(Error::NoWrite));
        assert_eq!(db.release(1), Err(Error::NoWrite));
        db.begin().expect("no write is open");
        for step in 0..steps {
            let said = format!("seed {seed}, step {step}");
            let name = names[drawn.below(3) as usize];
            let other = names[drawn.below(3) as usize];
            let key = drawn.key(keys);
            let mut look = step % 97 == 0;
            match drawn.below(90) {
                0..=2 => {
                    assert_eq!(db.savepoint(), Ok(marks.len() + 1), "{said}: a mark set");
                    marks.push(now.clone());
                    (set, deepest) = (set + 1, deepest.max(marks.len()));
                }
                3 | 4 => {
                    // One in four names a mark that is not there: none, or one past the last.
                    let mark = if drawn.below(4) == 0 {
                        [0, marks.len() + 1][drawn.below(2) as usize]
                    } else {
                        1 + drawn.below(marks.len() as u64 + 1) as usize
                    };
                    if mark == 0 || mark > marks.len() {
                        assert_eq!(db.rollback(mark), Err(Error::NoSuchMark), "{said}: back to mark {mark}");
                        refused += 1;
                    } else {
                        assert_eq!(db.rollback(mark), Ok(()), "{said}: back to mark {mark} of {}", marks.len());
                        back_over += usize::from(mark < marks.len());
                        marks.truncate(mark);
                        now = marks.pop().expect("it is there");
                        back += 1;
                    }
                    look = true;
                }
                5 => {
                    let mark = if drawn.below(4) == 0 {
                        [0, marks.len() + 1][drawn.below(2) as usize]
                    } else {
                        1 + drawn.below(marks.len() as u64 + 1) as usize
                    };
                    if mark == 0 || mark > marks.len() {
                        assert_eq!(db.release(mark), Err(Error::NoSuchMark), "{said}: mark {mark} taken away");
                        refused += 1;
                    } else {
                        assert_eq!(db.release(mark), Ok(()), "{said}: mark {mark} taken away");
                        marks.truncate(mark - 1);
                        released += 1;
                    }
                    look = true;
                }
                6 => {
                    let range = drawn.range(keys);
                    let gone = now.get(name).map(|rows| within(rows, &range)).unwrap_or_default();
                    assert_eq!(db.delete_range(name, &range), Ok(gone.len() as u64), "{said}: a range deleted");
                    gone.iter().for_each(|(key, _)| drop(now.get_mut(name).expect("it is there").remove(key)));
                }
                7 => {
                    let swapped = db.swap(name, other);
                    let both = now.contains_key(name) && now.contains_key(other);
                    assert_eq!(swapped, if both { Ok(()) } else { Err(Error::NoSuchTree) }, "{said}: a swap");
                    if both && name != other {
                        let (one, two) = (now.remove(name).expect("it is there"), now.remove(other).expect("it is"));
                        now.insert(name.to_vec(), two);
                        now.insert(other.to_vec(), one);
                    }
                }
                8 => {
                    let expected = match (now.contains_key(name), now.contains_key(other)) {
                        (false, _) => Err(Error::NoSuchTree),
                        (true, true) => Err(Error::TreeThere),
                        (true, false) => Ok(()),
                    };
                    assert_eq!(db.rename(name, other), expected, "{said}: a tree named again");
                    if expected.is_ok() {
                        let moved = now.remove(name).expect("it is there");
                        now.insert(other.to_vec(), moved);
                    }
                }
                9 => assert_eq!(db.drop_tree(name), Ok(now.remove(name).is_some()), "{said}: a tree dropped"),
                10 => {
                    let expected = if now.contains_key(name) { Err(Error::TreeThere) } else { Ok(()) };
                    assert_eq!(db.create_tree(name, Layout::default()), expected, "{said}: a tree made");
                    now.entry(name.to_vec()).or_default();
                }
                11 if drawn.below(8) == 0 => {
                    // A commit ends the write, and its marks with it: the next write's are numbered from one.
                    assert!(db.commit().is_ok(), "{said}");
                    assert_eq!(db.rollback(1), Err(Error::NoWrite), "{said}");
                    db.begin().expect("no write is open");
                    assert_eq!(db.rollback(1), Err(Error::NoSuchMark), "{said}: a mark of the write before");
                    marks.clear();
                    look = true;
                }
                rest if rest % 4 == 0 => {
                    let was = db.delete(name, &key).expect("a write is open");
                    let had = now.get_mut(name).is_some_and(|rows| rows.remove(&key).is_some());
                    assert_eq!(was, had, "{said}: whether what was deleted was there");
                }
                _ => {
                    let value = drawn.value(most);
                    let was = db.put(name, &key, &value).expect("a write is open");
                    let had = now.entry(name.to_vec()).or_default().insert(key, value).is_some();
                    assert_eq!(was, had, "{said}: whether what was put was there");
                }
            }
            if look {
                let expected: Vec<(Vec<u8>, Rows)> =
                    now.iter().map(|(name, rows)| (name.clone(), rows.clone())).collect();
                assert!(seen(&mut db) == expected, "{said}: what the write has, with {} marks set", marks.len());
            }
        }
        // And each mark still set is what it was, the last first.
        while let Some(was) = marks.pop() {
            assert_eq!(db.rollback(marks.len() + 1), Ok(()));
            let expected: Vec<(Vec<u8>, Rows)> = was.into_iter().collect();
            assert!(seen(&mut db) == expected, "seed {seed}: mark {} at the end", marks.len() + 1);
        }
        assert!(
            set > 60 && back > 30 && back_over > 5 && released > 10 && refused > 10 && deepest > 3,
            "seed {seed}: {set} set, {back} gone back to, {back_over} over later ones, {released} taken away, {refused} refused, {deepest} deep"
        );
        eprintln!(
            "tree: seed {seed}: {set} marks set, {back} gone back to, {released} taken away, {deepest} at once, in {} pages",
            db.store().end()
        );
    }
}

/// A change stopped at a read, after a mark, has not touched the mark: going back to it is having what there
/// was. And one that is not stopped has not either, though it changes nodes the mark shares.
#[test]
fn a_mark_is_what_it_was_whatever_is_done_or_stopped_after_it() {
    let long = vec![b'n'; 1200];
    let made = || {
        let file = StopsAt { file: Sim::new(), reads: 0.into(), stop: None.into() };
        let mut db = Db::create(file, 4096, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..1000 {
            db.put(&long, format!("row/{n:08}").as_bytes(), &[7; 300]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        // Some of the tree is the write's own by the time the mark is set, and some still pages.
        for n in (0..1000).step_by(90) {
            db.put(&long, format!("row/{n:08}").as_bytes(), b"the write's own").expect("a write is open");
        }
        db
    };
    let before = seen(&mut made());
    let range = (Bound::Included(b"row/00000100".to_vec()), Bound::Excluded(b"row/00000900".to_vec()));
    let mut stopped = 0;
    for stop in 0..400 {
        let mut db = made();
        assert_eq!(db.savepoint(), Ok(1));
        db.put(&long, b"row/00000500", b"after the mark").expect("a write is open");
        let reads = db.store().file().reads.get();
        db.store().file().stop.set(Some(reads + stop));
        let answered = db.delete_range(&long, &range);
        // It made fewer reads than that: it has been stopped at every one.
        db.store().file().stop.set(None);
        stopped += u32::from(answered.is_err());
        assert!(seen(&mut db) != before, "the write has what was done after the mark");
        assert_eq!(db.rollback(1), Ok(()));
        assert!(seen(&mut db) == before, "stopped at read {stop}: back at the mark, the write is not as it was");
        assert_eq!(db.rollback(1), Err(Error::NoSuchMark));
        if answered.is_ok() {
            break;
        }
    }
    assert!(stopped > 0, "the range was never stopped");
}

/// A database told to forget reads its pages from the file again, holds each to its checksum again, and
/// answers as it did: the newest commit, a held one, and a write that is open with what it has changed.
#[test]
fn a_database_that_forgets_reads_the_file_again_and_answers_the_same() {
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    for n in 0..3000 {
        db.put(b"t", format!("row/{n:08}").as_bytes(), &[n as u8; 100]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let handle = db.hold();
    db.begin().expect("no write is open");
    db.put(b"t", b"row/00001500", b"the write's own").expect("a write is open");
    let all = (Bound::Unbounded, Bound::Unbounded);
    let asked = |db: &mut Db<Sim>| {
        let held = db.scan(At::Held(handle), b"t", &all, false, usize::MAX).expect("it is read");
        (held, db.get(At::Writing, b"t", b"row/00001500"), db.get(At::Writing, b"t", b"row/00000007"))
    };
    let before = asked(&mut db);
    let reads = |db: &Db<Sim>| db.store().file().asked(hardwood_sim::Call::CopyOut).0;
    // Everything it needs it keeps: asked again, it reads nothing.
    let kept = reads(&db);
    assert!(asked(&mut db) == before && reads(&db) == kept, "asked again, it read the file");
    db.forget();
    assert!(asked(&mut db) == before, "it answers otherwise after forgetting");
    let read = reads(&db) - kept;
    assert!(read > 80, "it read the file {read} times after forgetting");
    // And it believes none: a page changed in the file while it was forgotten is found out.
    db.forget();
    let size = db.store().page_size() as u64;
    let root = db.root(At::Newest).expect("it is there").expect("it has a tree").child.page.get();
    let mut byte = [0];
    hardwood_kernel::system::File::copy_out(db.store().file(), root * size + 100, &mut byte).expect("it is there");
    hardwood_kernel::system::File::write(db.store_mut().file_mut(), root * size + 100, &[byte[0] ^ 1])
        .expect("written");
    assert!(matches!(db.get(At::Newest, b"t", b"row/00000007"), Err(Error::Store(store::Error::Damaged { .. }))));
}

/// What a commit begins at is asked of a write only while one is open.
#[test]
fn the_root_of_the_open_write_is_asked_only_while_a_write_is_open() {
    let mut db = made(Sim::new());
    assert_eq!(db.root(At::Writing).err(), Some(Error::NoWrite));
    assert_eq!(db.root(At::Newest), Ok(None));
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("a write is open");
    // The write has no root until it is committed: asked of it, this is the commit it began from.
    assert_eq!(db.root(At::Writing), Ok(None));
    db.commit().expect("it is committed");
    assert_eq!(db.root(At::Writing).err(), Some(Error::NoWrite));
    assert!(db.root(At::Newest).expect("it is asked").is_some());
}

/// Each page's bytes, from the first: one page that differs between two copies of the file is a page written
/// between them.
fn written_between(before: &[u8], after: &[u8], page: usize) -> Vec<u64> {
    (1..after.len() / page)
        .filter(|n| before.get(n * page..(n + 1) * page) != Some(&after[n * page..(n + 1) * page]))
        .map(|n| n as u64)
        .collect()
}

/// A tree is verified from its root down, each page against what its parent holds, through branches to leaves; and
/// only the pages stamped after `since` are read, so that damage to an older page is not found, and to a newer one
/// is.
#[test]
fn verifying_reads_every_page_stamped_since_and_no_other() {
    use hardwood_kernel::system::File;
    let page = 4096;
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    for n in 0..200u32 {
        db.put(b"t", &n.to_be_bytes(), &[n as u8; 100]).expect("it is put");
    }
    db.commit().expect("it is committed");
    let first = db.seq(At::Newest).expect("it is there");
    let after_first = db.store().file().bytes().to_vec();
    db.begin().expect("no write is open");
    db.put(b"t", &7u32.to_be_bytes(), b"again").expect("it is put");
    db.commit().expect("it is committed");
    let catalog = db.root(At::Newest).expect("it is there").expect("it has trees").child.page.get();
    let newer = written_between(&after_first, db.store().file().bytes(), page);
    let older: Vec<u64> = written_between(made(Sim::new()).store().file().bytes(), &after_first, page)
        .into_iter()
        .filter(|n| !newer.contains(n))
        .collect();
    assert!(newer.len() >= 2 && older.len() >= 2, "{newer:?} written since the first commit, {older:?} before");
    // Whole, it verifies from any commit: a branch's children are the level below it.
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.verify(first), Ok(()));
    let damage = |db: &mut Db<Sim>, pages: &[u64]| {
        for n in pages {
            db.store_mut().file_mut().write(n * page as u64 + 100, &[0xEE; 8]).expect("it is written");
        }
        db.forget();
    };
    // Pages only the first commit wrote are stamped at it: not read from it, read from before it.
    damage(&mut db, &older);
    assert_eq!(db.verify(first), Ok(()));
    assert!(db.verify(Seq::NONE).is_err());
    // A page written since, under the catalog's root, is read.
    let under: Vec<u64> = newer.into_iter().filter(|n| *n != catalog).collect();
    damage(&mut db, &under);
    assert!(db.verify(first).is_err());
}

/// A write spills what it has in memory once it has more nodes there than its bound, and reads and commits the
/// same through the pages it spilled. One whose root, spilled, has a single child gives way to the child, and the
/// page written for it and not used is free again, once.
#[test]
fn a_write_that_spills_reads_and_commits_the_same() {
    let mut db = made(Sim::new());
    let key = |n: u32| format!("k{n:03}").into_bytes();
    db.begin().expect("no write is open");
    for n in 0..160 {
        db.put(b"t", &key(n), &[n as u8; 100]).expect("it is put");
    }
    db.commit().expect("it is committed");
    db.set_bound(0);
    db.begin().expect("no write is open");
    // Every row but the first leaf's, a hundred and twenty-eight deletes: two looks at what is in memory.
    for n in 32..160 {
        assert_eq!(db.delete(b"t", &key(n)), Ok(true));
    }
    assert!(!db.spilled_pages().is_empty(), "it spilled");
    for n in 0..160 {
        let wanted = (n < 32).then(|| vec![n as u8; 100]);
        assert_eq!(db.get(At::Writing, b"t", &key(n)), Ok(wanted), "{n}, in the write");
    }
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(32));
}

/// The pages the file's log says were written since it was last forgotten.
fn written(db: &Db<Sim>) -> BTreeSet<u64> {
    let mut pages = BTreeSet::new();
    for (asked, _) in db.store().file().log() {
        if let hardwood_sim::Asked::Write { at, bytes } = asked
            && !bytes.is_empty()
        {
            pages.extend(at / 4096..=(at + bytes.len() as u64 - 1) / 4096);
        }
    }
    pages
}

/// A write spills once what it has in memory passes the bound, and not while it is at it: with a bound of two pages, five
/// rows of a thousand bytes are counted at two pages and stay, and ten at three spill.
#[test]
fn a_write_at_its_bound_does_not_spill_and_one_past_it_does() {
    let mut db = made(Sim::new());
    db.set_bound(2);
    db.begin().expect("no write is open");
    // A row is four bytes of key and a thousand of value: five bring 5,020 bytes, past the page a count waits for.
    for n in 0..5_u32 {
        db.put(b"t", &n.to_be_bytes(), &[n as u8; 1000]).expect("it is put");
    }
    assert_eq!(db.held_pages(), 2);
    assert!(db.spilled_pages().is_empty(), "a write at its bound spilled");
    for n in 5..10_u32 {
        db.put(b"t", &n.to_be_bytes(), &[n as u8; 1000]).expect("it is put");
    }
    assert!(!db.spilled_pages().is_empty(), "a write past its bound did not spill");
    db.commit().expect("it is committed");
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(10));
}

/// A spill takes its pages in runs as a commit does, a run for its pages that go one at a time and one for each value of
/// several pages: in a file with nothing free, the file grows by the pages the spill wrote and by nothing it did not,
/// and nothing is left free.
#[test]
fn a_spill_takes_from_the_end_of_the_file_what_it_writes_and_no_more() {
    let mut db = made(Sim::new());
    let end = db.store().end();
    db.set_bound(2);
    db.begin().expect("no write is open");
    for n in 0..4_u32 {
        db.put(b"t", &n.to_be_bytes(), &[n as u8; 1000]).expect("it is put");
    }
    assert!(db.spilled_pages().is_empty());
    // Three pages of value bring the write past its bound.
    db.store_mut().file_mut().forget_log();
    db.put(b"t", b"big", &[9; 3 * 4096 - 100]).expect("it is put");
    let written = written(&db);
    assert!(written.len() >= 4, "it spilled the value and a leaf: {written:?}");
    assert_eq!(db.store().end() - end, written.len() as u64, "the file grew by more than was written: {written:?}");
    assert_eq!(db.spilled_pages().len(), written.len(), "a page is the write's that it did not write");
    assert_eq!(db.space().free().count(), 0, "a run was taken and not filled");
    db.commit().expect("it is committed");
    assert_eq!(db.get(At::Newest, b"t", b"big"), Ok(Some(vec![9; 3 * 4096 - 100])));
}

/// A spill with free extents to take puts its pages that go one at a time into them, as a commit does: nothing past the
/// end of the file, and only pages it writes are the write's.
#[test]
fn a_spill_puts_its_single_pages_into_the_free_extents_it_takes() {
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    for n in 0..60_u32 {
        db.put(b"old", &n.to_be_bytes(), &[n as u8; 1000]).expect("it is put");
    }
    db.commit().expect("it is committed");
    db.begin().expect("no write is open");
    assert_eq!(db.drop_tree(b"old"), Ok(true));
    db.commit().expect("it is committed");
    // A commit that frees what was dropped.
    db.begin().expect("no write is open");
    db.put(b"x", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    let free: u64 = db.space().free().map(|(_, pages)| pages).sum();
    let end = db.store().end();
    db.set_bound(2);
    db.begin().expect("no write is open");
    db.store_mut().file_mut().forget_log();
    for n in 0..10_u32 {
        db.put(b"t", &n.to_be_bytes(), &[n as u8; 1000]).expect("it is put");
    }
    let written = written(&db);
    assert!(free >= 4 && !written.is_empty(), "{free} pages free, {written:?} written");
    assert_eq!(db.store().end(), end, "a spill with {free} pages free grew the file: {written:?}");
    assert_eq!(db.spilled_pages().len(), written.len(), "a page is the write's that it did not write");
    db.commit().expect("it is committed");
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(10));
}

/// A write that changes again what it spilled spills it again into the pages it spilled before: what it read back of
/// them is reached by nothing, and free at its next spill. So the file holds what the write has, however often it
/// spills, and not every spill of it.
#[test]
fn a_write_spilled_again_and_again_takes_no_more_than_it_holds() {
    let mut db = made(Sim::new());
    db.set_bound(2);
    db.begin().expect("no write is open");
    let mut ends = Vec::new();
    for round in 0..40_u8 {
        for n in 0..20_u32 {
            db.put(b"t", &n.to_be_bytes(), &[round; 1000]).expect("it is put");
        }
        ends.push(db.store().end());
    }
    assert!(ends.iter().all(|end| *end == ends[0]), "the file grew as the write spilled again: {ends:?}");
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    for n in 0..20_u32 {
        assert_eq!(db.get(At::Newest, b"t", &n.to_be_bytes()), Ok(Some(vec![39; 1000])));
    }
}

/// So it is with values in pages of their own: one put over, or taken away, since its leaf was read back is free at
/// the next spill, and one carried on, or appended to, is not.
#[test]
fn a_write_that_puts_long_values_over_and_over_takes_no_more_than_it_holds() {
    let mut db = made(Sim::new());
    db.set_bound(2);
    db.begin().expect("no write is open");
    let long = |round: u8, n: u32| vec![round ^ n as u8; 9_000 + n as usize];
    for n in 100..104_u32 {
        db.put(b"t", &n.to_be_bytes(), &long(7, n)).expect("it is put");
    }
    db.put(b"t", b"grown", &long(9, 0)).expect("it is put");
    let mut ends = Vec::new();
    for round in 0..40_u8 {
        // Each round puts over all but the last key of each four, and puts the last back as it was or takes it away.
        for n in 0..20_u32 {
            let _ = match (n % 4, round % 2) {
                (3, 0) => db.put(b"t", &n.to_be_bytes(), &long(0, n)).expect("it is put"),
                (3, _) => db.delete(b"t", &n.to_be_bytes()).expect("a write is open"),
                _ => db.put(b"t", &n.to_be_bytes(), &long(round, n)).expect("it is put"),
            };
        }
        let _ = db.append(b"t", b"grown", &[round; 500]).expect("a write is open");
        ends.push(db.store().end());
    }
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    for n in (0..20_u32).chain(100..104) {
        let wanted = match n {
            100.. => Some(long(7, n)),
            _ => (n % 4 != 3).then(|| long(39, n)),
        };
        assert_eq!(db.get(At::Newest, b"t", &n.to_be_bytes()), Ok(wanted), "{n}");
    }
    let grown: Vec<u8> = long(9, 0).into_iter().chain((0..40_u8).flat_map(|round| [round; 500])).collect();
    assert_eq!(db.get(At::Newest, b"t", b"grown"), Ok(Some(grown)));
    // What is appended grows the value by 19,500 bytes, five pages, and its tail wants its pages together as it grows,
    // a few rounds' worth at a time: twice that, and nothing else. Every spill kept, it grew by 84.
    let grew = ends.last().copied().unwrap_or_default() - ends[1];
    assert!(grew <= 10, "the file grew by {grew} as the write spilled again: {ends:?}");
}

/// A value of the commit before is that commit's: the write that puts it over after spilling its leaf, and spills
/// again, leaves it where it lies for whoever reads that commit, and its commit is what frees it.
#[test]
fn a_value_of_the_commit_before_put_over_after_a_spill_is_left_where_it_lies() {
    let mut db = made(Sim::new());
    let long = |byte: u8| vec![byte; 9_000];
    db.begin().expect("no write is open");
    for n in 0..4_u32 {
        db.put(b"t", &n.to_be_bytes(), &long(1)).expect("it is put");
    }
    db.commit().expect("it is committed");
    db.set_bound(2);
    db.begin().expect("no write is open");
    for round in 2..12_u8 {
        // A row beside them brings their leaf into memory, to be spilled with them; then they are put over.
        for n in 100..110_u32 {
            db.put(b"t", &n.to_be_bytes(), &[round; 1000]).expect("it is put");
        }
        for n in 0..4_u32 {
            db.put(b"t", &n.to_be_bytes(), &long(round)).expect("it is put");
        }
    }
    // Spills that take every page there is free, and more.
    for n in 200..260_u32 {
        db.put(b"t", &n.to_be_bytes(), &long(n as u8)).expect("it is put");
    }
    for n in 0..4_u32 {
        assert_eq!(db.get(At::Newest, b"t", &n.to_be_bytes()), Ok(Some(long(1))), "{n}, of the commit before");
    }
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.get(At::Newest, b"t", &0_u32.to_be_bytes()), Ok(Some(long(11))));
}

/// What a write spilled before a mark is the mark's: spilled again after it, it is not given back, and a rollback to
/// the mark reads it as it was.
#[test]
fn what_was_spilled_before_a_mark_is_kept_for_it_through_every_spill_after() {
    let mut db = made(Sim::new());
    db.set_bound(2);
    db.begin().expect("no write is open");
    for n in 0..20_u32 {
        db.put(b"t", &n.to_be_bytes(), &[1; 1000]).expect("it is put");
    }
    assert!(!db.spilled_pages().is_empty(), "it spilled before the mark");
    let mark = db.savepoint().expect("a write is open");
    for round in 2..12_u8 {
        for n in 0..20_u32 {
            db.put(b"t", &n.to_be_bytes(), &[round; 1000]).expect("it is put");
        }
    }
    db.rollback(mark).expect("it is set");
    for n in 0..20_u32 {
        assert_eq!(db.get(At::Writing, b"t", &n.to_be_bytes()), Ok(Some(vec![1; 1000])), "{n}");
    }
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
}

/// What a checkpointer writes again is what it does not vouch for: of a commit after the last it vouches for, nothing,
/// not the pages of its trees nor what it says of the space; of those up to it, every page the newest commit reaches.
#[test]
fn what_is_written_again_is_what_is_not_vouched_for_and_nothing_else() {
    let mut db = made(Sim::new());
    // Each commit's number, and the pages its commit wrote.
    let mut commits = Vec::new();
    for (n, tree) in [(0_u32, &b"old"[..]), (1, b"t"), (2, b"u")] {
        db.begin().expect("no write is open");
        if n == 1 {
            assert_eq!(db.drop_tree(b"old"), Ok(true));
        }
        for k in 0..40_u32 {
            db.put(tree, &k.to_be_bytes(), &[n as u8; 300]).expect("it is put");
        }
        db.store_mut().file_mut().forget_log();
        db.commit().expect("it is committed");
        commits.push((db.seq(At::Newest).expect("it is read"), written(&db)));
    }
    let space = db.space_of(At::Newest).expect("it is read").expect("the newest commit says what is free");
    let space: BTreeSet<u64> =
        chain::pages(db.store().file().bytes(), space, 4096).into_iter().map(|(page, _)| page).collect();
    let again = |db: &mut Db<Sim>, to: Seq| {
        db.store_mut().file_mut().forget_log();
        db.write_again(Seq::NONE, to).expect("it is written again");
        written(db)
    };
    let ((second, wrote_second), (newest, wrote_newest)) = (&commits[1], &commits[2]);
    assert_eq!(again(&mut db, Seq::NONE), BTreeSet::new(), "everything is vouched for");
    let all = again(&mut db, *newest);
    assert!(space.is_subset(&all) && wrote_newest.is_subset(&all), "{all:?}: the newest commit wrote {wrote_newest:?}");
    let before = again(&mut db, *second);
    // What the second commit wrote and the newest still reaches is written again, and nothing of the newest.
    let reached: BTreeSet<u64> = wrote_second.intersection(&all).copied().collect();
    assert!(
        !reached.is_empty() && reached.is_subset(&before),
        "{before:?}: the second wrote {reached:?} still reached"
    );
    assert!(before.is_disjoint(wrote_newest), "{before:?}: the newest commit wrote {wrote_newest:?}");
}

/// A tree of three levels cut down to the rows of one leaf, then spilled: the branches over that leaf give way as
/// the spill writes them, and the pages written for them and not used are free again, once.
#[test]
fn a_spill_whose_branches_give_way_frees_what_it_wrote_for_them() {
    let mut db = made(Sim::new());
    let key = |n: u32| format!("k{n:04}").into_bytes();
    db.begin().expect("no write is open");
    for n in 0..3000 {
        db.put(b"t", &key(n), &[n as u8; 100]).expect("it is put");
    }
    db.commit().expect("it is committed");
    let root = db.root(At::Newest).expect("it is there");
    assert!(root.is_some());
    db.set_bound(0);
    db.begin().expect("no write is open");
    let range = (Bound::Included(key(10)), Bound::Unbounded);
    assert_eq!(db.delete_range(b"t", &range), Ok(2990));
    for n in 0..63 {
        db.put(b"t", &key(n % 10), &[7; 100]).expect("it is put");
    }
    assert!(!db.spilled_pages().is_empty(), "it spilled");
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(10));
}

/// A write abandoned before any commit has said anything of the space: followed from nothing, the space is as a new
/// file's, and nothing the write spilled is taken from it.
#[test]
fn a_write_abandoned_before_the_first_commit_leaves_a_new_file_s_space() {
    let mut db = made(Sim::new());
    let end = db.store().end();
    db.set_bound(0);
    db.begin().expect("no write is open");
    for n in 0..400_u32 {
        db.put(b"t", &n.to_be_bytes(), &[7; 100]).expect("it is put");
    }
    assert!(!db.spilled_pages().is_empty() && db.store().end() > end, "it spilled");
    db.abandon();
    assert!(db.is_abandoned());
    db.follow(Seq::NONE, None, None).expect("it follows");
    assert_eq!(db.dropped().count(), 0);
    assert!(!db.is_abandoned());
    assert_eq!(db.store().end(), end);
    assert_eq!((db.space().free().count(), db.space().queued().count()), (0, 0));
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    assert_eq!(db.verify(Seq::NONE), Ok(()));
}

/// The same of a file whose commits dropped what nothing has read since: followed from nothing, nothing waits.
#[test]
fn followed_from_nothing_after_a_write_abandoned_nothing_dropped_waits() {
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    for n in 0..20_000_u32 {
        db.put(b"t", &n.to_be_bytes(), &[7; 100]).expect("it is put");
    }
    db.commit().expect("it is committed");
    db.begin().expect("no write is open");
    db.drop_tree(b"t").expect("it is dropped");
    db.commit().expect("it is committed");
    assert!(db.dropped().count() > 0, "what was dropped is yet to be read");
    db.begin().expect("no write is open");
    db.abandon();
    db.follow(Seq::NONE, None, None).expect("it follows");
    assert_eq!((db.dropped().count(), db.space().queued().count(), db.space().free().count()), (0, 0, 0));
}

/// A write into one new tree holds it in memory as one leaf, however many rows it is: it is spilled as what it holds
/// passes the bound, in order or scattered, of puts or of rows read back to be changed, and no more than an eighth of
/// the bound and one operation late. What it holds is its rows' bytes where it holds the leaf as rows, and its
/// buffers' pages where it holds it as bytes (W5), each weighed as it grows.
#[test]
fn a_write_into_one_tree_spills_as_its_rows_pass_the_bound() {
    const PAGES: usize = 64;
    for (scattered, by_rows) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("scattered {scattered}, by rows {by_rows}");
        let mut db = made(Sim::new());
        #[cfg(debug_assertions)]
        db.write_by_rows(by_rows);
        db.set_bound(PAGES);
        db.begin().expect("no write is open");
        let key = |n: u32| (if scattered { n.wrapping_mul(2_654_435_761) } else { n }).to_be_bytes();
        let mut first = None;
        for n in 0..4000_u32 {
            let held = db.held_pages();
            db.put(b"t", &key(n), &[n as u8; 100]).expect("it is put");
            if first.is_none() && !db.spilled_pages().is_empty() {
                first = Some(held);
            }
        }
        // What it held before the put that spilled it: the bound passed by that put, and no more than an eighth late.
        assert!(
            first.is_some_and(|held| (PAGES..=PAGES + PAGES / 8 + 1).contains(&held)),
            "{case}: {first:?} of {PAGES}"
        );
        db.commit().expect("it is committed");
        // Rows read back to be changed count as those put do: a few short puts, each bringing in a leaf of a page.
        db.set_bound(16);
        db.begin().expect("no write is open");
        for n in (0..4000_u32).step_by(30) {
            db.put(b"t", &key(n), b"short").expect("it is put");
        }
        assert!(!db.spilled_pages().is_empty(), "{case}: what it read back passed the bound");
        db.commit().expect("it is committed");
        db.forget();
        assert_eq!(db.verify(Seq::NONE), Ok(()));
        assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(4000));
    }
}

/// Tens of megabytes put in one write into one new tree, at the bound there is: it spills, and what it has in memory
/// never passes the bound by more than an eighth and what one operation brings, whatever order the keys come in, of
/// small values and of values near the most a record holds; and the rows read in the write and once committed are
/// those put.
#[test]
fn a_write_of_tens_of_megabytes_keeps_to_the_bound_there_is() {
    use hardwood_kernel::tree::BOUND;
    for (count, size) in [(40_000_u32, 1000_usize), (60, 900 << 10)] {
        for scattered in [false, true] {
            let case = format!("{count} of {size}, scattered {scattered}");
            let mut db = made(Sim::new());
            db.begin().expect("no write is open");
            let key = |n: u32| (if scattered { n.wrapping_mul(2_654_435_761) } else { n }).to_be_bytes();
            let value = |n: u32| vec![(n % 251) as u8; size];
            let (mut spilled, mut most) = (0, 0);
            for n in 0..count {
                db.put(b"t", &key(n), &value(n)).expect("it is put");
                spilled = spilled.max(db.spilled_pages().len());
                // Asking is a walk of every row: of the small ones it is asked now and then.
                if size > 4096 || n % 32 == 0 {
                    most = most.max(db.held_pages());
                }
            }
            assert!(spilled > 0, "{case}: it spilled");
            let late = BOUND / 8 + size / 4096 + 1;
            assert!(most <= BOUND + late, "{case}: {most} pages in memory, of a bound of {BOUND}");
            assert!(most > BOUND / 2, "{case}: {most} pages in memory, and no sooner than it need be");
            let mut rows: Vec<_> = (0..count).map(|n| (key(n).to_vec(), value(n))).collect();
            rows.sort();
            let all = (Bound::Unbounded, Bound::Unbounded);
            assert!(db.scan(At::Writing, b"t", &all, false, usize::MAX).as_ref() == Ok(&rows), "{case}: in the write");
            db.commit().expect("it is committed");
            db.forget();
            assert!(db.scan(At::Newest, b"t", &all, false, usize::MAX).as_ref() == Ok(&rows), "{case}: committed");
            assert_eq!(db.verify(Seq::NONE), Ok(()), "{case}");
        }
    }
}

/// A leaf past the bound is counted after the put that brings it past, whichever put of the write that is.
#[test]
fn what_passes_the_bound_is_counted_by_the_operation_that_passes_it() {
    for before in 0..70_u32 {
        let mut db = made(Sim::new());
        db.set_bound(64);
        db.begin().expect("no write is open");
        for n in 0..before {
            db.put(b"t", &n.to_be_bytes(), b"v").expect("it is put");
        }
        assert!(db.spilled_pages().is_empty());
        db.put(b"t", b"large", &vec![1; 65 * 4096]).expect("it is put");
        assert!(!db.spilled_pages().is_empty(), "after {before}");
        assert_eq!(db.held_pages(), 0, "after {before}");
    }
}

/// What a row's key brings counts toward the bound as its value's does: rows of long keys and empty values spill as they
/// pass it.
#[test]
fn rows_of_long_keys_and_empty_values_spill_as_they_pass_the_bound() {
    let mut db = made(Sim::new());
    db.set_bound(2);
    db.begin().expect("no write is open");
    // Forty keys of five hundred bytes are five pages.
    for n in 0..40_u32 {
        db.put(b"t", &[&n.to_be_bytes()[..], &[7; 496]].concat(), b"").expect("it is put");
    }
    assert!(!db.spilled_pages().is_empty(), "a write past its bound did not spill");
    db.commit().expect("it is committed");
    assert_eq!(db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded)), Ok(40));
}

/// Extents within what is given out are held out whatever the store has met, since nothing grows: what holding out
/// refuses is a write open and what growing the file refuses, and a store that met damage refuses to grow.
#[test]
fn extents_within_the_file_are_held_out_by_a_store_that_met_damage() {
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    db.forget();
    let size = db.store().page_size() as u64;
    let root = db.root(At::Newest).expect("it is there").expect("it has a tree").child.page.get();
    let mut byte = [0];
    hardwood_kernel::system::File::copy_out(db.store().file(), root * size + 100, &mut byte).expect("it is there");
    hardwood_kernel::system::File::write(db.store_mut().file_mut(), root * size + 100, &[byte[0] ^ 1])
        .expect("written");
    assert!(matches!(db.get(At::Newest, b"t", b"k"), Err(Error::Store(store::Error::Damaged { .. }))));
    assert!(db.store().is_poisoned());
    let end = db.store().end();
    assert_eq!(db.hold_out(&[(end - 1, 1)]), Ok(()));
    assert_eq!(db.hold_out(&[(end - 1, 2)]), Err(Error::Store(store::Error::Poisoned)));
    assert_eq!(db.store().end(), end);
}

/// Where the epochs ended is rows of one form, four bytes and eight: one of another is damage and not an end, whichever
/// half of it is too short or too long.
#[test]
fn a_row_that_is_not_an_epoch_s_end_is_not_read_as_one() {
    use hardwood_kernel::tree::{EPOCHS, Error};
    let end = |key: &[u8], value: &[u8]| {
        let mut db = made(Sim::new());
        db.begin().expect("no write is open");
        db.put(EPOCHS, key, value).expect("it is put");
        db.commit().expect("it is committed");
        db.ends(At::Newest)
    };
    assert_eq!(end(&[0, 0, 0, 1], &[0, 0, 0, 9, 0, 0, 0, 2]), Ok(vec![(1, 9, 2)]));
    for (key, value) in [(4, 7), (4, 9), (3, 8), (5, 8), (5, 9), (3, 7), (4, 0)] {
        let read = end(&vec![1; key], &vec![2; value]);
        assert!(matches!(read, Err(Error::NotTheTree(_))), "{key} and {value} bytes: {read:?}");
    }
}

/// A row written over in a leaf more than half full reads the pages above it and its own, and nothing beside it.
#[test]
fn a_change_in_a_leaf_that_is_not_small_reads_no_other_leaf() {
    let mut db = made(Sim::new());
    db.begin().expect("no write is open");
    for n in 0..2000_u32 {
        db.put(b"t", &n.to_be_bytes(), &[7; 100]).expect("it is put");
    }
    db.commit().expect("it is committed");
    for n in (100..1900).step_by(97) {
        db.forget();
        let before = db.store().pages_read();
        db.begin().expect("no write is open");
        db.put(b"t", &u32::to_be_bytes(n), &[8; 100]).expect("it is put");
        db.commit().expect("it is committed");
        // The catalog's, the tree's root and the leaf, and what the commit reads of the space.
        let read = db.store().pages_read() - before;
        assert!(read <= 4, "{read} pages read to change row {n}");
    }
}
