//! What a write did, as its journal record says it: done again from the record it is the same commit, a mark
//! gone back to takes back what was done after it, and a commit another process made is followed and built on.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_format::journal::{Kind, Record, Writer};
use hardwood_format::seq::Seq;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::{At, Db, Done, Field, Layout};
use hardwood_sim::Sim;
use hardwood_sim::machine::Machine;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

/// Every tree's rows, by its name.
type Rows = BTreeMap<Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>>;

struct Drawn(u64);

impl Drawn {
    /// A key's number: half the time one of a few, so that a key is put and deleted again in a write, around its
    /// marks.
    fn key(&mut self) -> u64 {
        match self.below(2) {
            0 => self.below(4),
            _ => self.below(400),
        }
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % bound
    }
}

fn key(n: u64) -> Vec<u8> {
    format!("key/{n:05}").into_bytes()
}

/// A write of every kind of thing a write does, drawn from `drawn`, with marks set, gone back to and let go.
fn write(db: &mut Db<Sim>, drawn: &mut Drawn, ops: usize) {
    let names: [&[u8]; 3] = [b"a", b"b", b"c"];
    let mut marks = Vec::new();
    for _ in 0..ops {
        let tree = names[drawn.below(3) as usize];
        match drawn.below(26) {
            23 => marks.push(db.savepoint().expect("a write is open")),
            24 => {
                if let Some(mark) = marks.pop() {
                    db.rollback(mark).expect("it is set");
                }
            }
            25 => {
                if let Some(mark) = marks.pop() {
                    db.release(mark).expect("it is set");
                }
            }
            0..=9 => {
                let len = drawn.below(300) as usize;
                let value: Vec<u8> = (0..len).map(|at| (at as u64 * 7 + drawn.below(3)) as u8).collect();
                db.put(tree, &key(drawn.key()), &value).expect("a write is open");
            }
            10..=13 => {
                let _ = db.delete(tree, &key(drawn.key())).expect("a write is open");
            }
            14 => {
                let (low, high) = (drawn.below(400), drawn.below(400));
                let range = (Bound::Included(key(low.min(high))), Bound::Excluded(key(low.max(high))));
                db.delete_range(tree, &range).expect("a write is open");
            }
            15 => {
                let _ = db.drop_tree(tree).expect("a write is open");
            }
            16 => {
                let layout = Layout { sum: Some(Field { at: 0, width: 1 }), least_and_greatest: None };
                // Made again, it is refused: the tree is there.
                let _ = db.create_tree(b"made", layout);
            }
            17 => {
                let _ = db.rename(tree, names[drawn.below(3) as usize]);
            }
            18 => {
                let _ = db.swap(tree, names[drawn.below(3) as usize]);
            }
            19 => {
                let _ = db.insert_if_absent(tree, &key(drawn.below(400)), b"if absent").expect("a write is open");
            }
            20..=22 => {
                // A few keys appended to, in pieces of a few bytes and of a few pages, over commits.
                let len = if drawn.below(5) == 0 { 2000 + drawn.below(7000) } else { 1 + drawn.below(200) };
                let bytes: Vec<u8> = (0..len).map(|at| (at * 13 + drawn.below(5)) as u8).collect();
                let _ = db.append(tree, &key(drawn.below(6)), &bytes).expect("a write is open");
            }
            _ => unreachable!("drawn below 26"),
        }
    }
}

/// Every tree and every row of a commit.
fn rows(db: &mut Db<Sim>, at: At) -> Rows {
    let mut all = BTreeMap::new();
    for tree in db.trees(at).expect("it is read") {
        let rows = db.scan(at, &tree, &ALL, false, usize::MAX).expect("it is read");
        all.insert(tree, rows);
    }
    all
}

#[test]
fn what_a_write_did_is_what_it_says_and_a_mark_gone_back_to_takes_it_back() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("a write is open");
    // What changed nothing is not done.
    assert_eq!(db.delete(b"t", b"absent"), Ok(false));
    assert_eq!(db.delete_range(b"t", &(Bound::Included(b"x".to_vec()), Bound::Unbounded)), Ok(0));
    assert_eq!(db.drop_tree(b"absent"), Ok(false));
    let mark = db.savepoint().expect("a write is open");
    db.put(b"t", b"k2", b"v2").expect("a write is open");
    assert_eq!(db.delete(b"t", b"k"), Ok(true));
    let inner = db.savepoint().expect("a write is open");
    db.rename(b"t", b"u").expect("it is there");
    // The first put made the tree, which is done before the put.
    assert_eq!(db.done().map(<[Done]>::len), Ok(5));
    db.release(inner).expect("it is set");
    assert_eq!(db.done().map(<[Done]>::len), Ok(5), "a mark let go keeps what was done");
    db.rollback(mark).expect("it is set");
    let made = Done::Create { tree: b"t".to_vec(), layout: Default::default() };
    let put = Done::Put { tree: b"t".to_vec(), key: b"k".to_vec(), value: b"v".to_vec() };
    assert_eq!(db.done(), Ok(&[made, put][..]));
    db.commit().expect("it is committed");
    assert!(db.done().is_err(), "no write is open");
}

/// A key put or deleted again, with nothing between but puts and deletes of other keys, is said once, where it was
/// first said and as it was last done: those come to the same in any order. Anything else between, or a mark, and
/// both are said, a rollback keeping what was said before the mark.
#[test]
fn a_key_put_again_is_said_once_as_it_was_last_done() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let put = |key: &[u8], value: &[u8]| Done::Put { tree: b"t".to_vec(), key: key.to_vec(), value: value.to_vec() };
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"1").expect("a write is open");
    db.put(b"t", b"j", b"1").expect("a write is open");
    db.put(b"t", b"k", b"2").expect("a write is open");
    assert_eq!(db.delete(b"t", b"j"), Ok(true));
    let made = Done::Create { tree: b"t".to_vec(), layout: Default::default() };
    let gone = Done::Delete { tree: b"t".to_vec(), key: b"j".to_vec() };
    assert_eq!(db.done(), Ok(&[made.clone(), put(b"k", b"2"), gone.clone()][..]));
    let _ = db.append(b"t", b"k", b"+").expect("a write is open");
    db.put(b"t", b"k", b"3").expect("a write is open");
    let mark = db.savepoint().expect("a write is open");
    db.put(b"t", b"k", b"4").expect("a write is open");
    db.put(b"t", b"k", b"5").expect("a write is open");
    assert_eq!(db.done().map(<[Done]>::len), Ok(6), "{:?}", db.done());
    assert_eq!(db.done().map(|done| done[5].clone()), Ok(put(b"k", b"5")));
    db.rollback(mark).expect("it is set");
    db.put(b"t", b"k", b"6").expect("a write is open");
    let done = db.done().expect("a write is open").to_vec();
    assert_eq!(done[..3], [made, put(b"k", b"2"), gone]);
    assert_eq!(done[4..], [put(b"k", b"3"), put(b"k", b"6")]);
    db.commit().expect("it is committed");
    assert_eq!(db.get(At::Newest, b"t", b"k"), Ok(Some(b"6".to_vec())));
}

#[test]
fn a_write_done_again_from_its_record_is_the_commit_it_made() {
    for seed in 0..12 {
        let mut drawn = Drawn(seed);
        let (mut live, mut replayed) = (
            Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database"),
            Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database"),
        );
        for commit in 1..=6 {
            live.begin().expect("no write is open");
            write(&mut live, &mut drawn, 120);
            // The record as the journal would carry it, written and read back.
            let mut bytes = vec![0; Record::MOST];
            let seq = live.seq(At::Writing).expect("a write is open");
            let mut writer = Writer::new(&mut bytes, Kind::Commit { seq, content: [0; 16] }, 1, Seq::NONE, [0; 16])
                .expect("there is room");
            for done in live.done().expect("a write is open") {
                writer.push(&done.op()).expect("there is room");
            }
            let len = writer.finish();
            live.commit().expect("it is committed");
            let record = Record::read(&bytes[..len]).expect("it is whole");
            replayed.begin_as(seq).expect("no write is open");
            for op in record.ops() {
                replayed.apply(&op).expect("it is done again as it was done");
            }
            replayed.commit().expect("it is committed");
            let (one, other) = (rows(&mut live, At::Newest), rows(&mut replayed, At::Newest));
            assert!(one == other, "seed {seed}, commit {commit}: the replay is not the commit");
            assert_eq!(live.content(At::Newest), replayed.content(At::Newest), "seed {seed}, commit {commit}");
        }
    }
}

#[test]
fn the_content_hash_is_every_tree_s_summed() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    assert_eq!(db.content(At::Newest), Ok([0; 16]));
    db.begin().expect("no write is open");
    db.put(b"a", b"k", b"v").expect("a write is open");
    db.put(b"b", b"k", b"w").expect("a write is open");
    db.commit().expect("it is committed");
    let each = |db: &mut Db<Sim>, tree: &[u8]| db.content_hash(At::Newest, tree).expect("it is there");
    let sum = each(&mut db, b"a").wrapping_add(each(&mut db, b"b"));
    assert_eq!(db.content(At::Newest), Ok(sum.to_le_bytes()));
    assert_ne!(sum, 0);
}

/// Two processes, one data file: each commits in turn, each following the other's commit before it builds on it,
/// as the lock file will say it. Each reads what the other committed, and the space each has is the one the
/// other left.
#[test]
fn a_commit_another_process_made_is_followed_and_built_on() {
    let machine = Machine::new();
    let (mut one, mut other) = (machine.process(), machine.process());
    let mut first = Db::create(one.data().expect("it is made"), PAGE, WHICH).expect("it takes a database");
    let mut second = Db::open(other.data().expect("it is there")).expect("it is a database");
    let mut drawn = Drawn(7);
    let mut seq = Seq::NONE;
    for turn in 0..10 {
        let (making, following) = if turn % 2 == 0 { (&mut first, &mut second) } else { (&mut second, &mut first) };
        seq = seq.next().expect("an epoch has room");
        making.begin_as(seq).expect("no write is open");
        write_on(making, &mut drawn);
        making.commit().expect("it is committed");
        let root = making.root(At::Newest).expect("it is there").map(|root| (root.child, root.height));
        let space = making.space_of(At::Newest).expect("it is there");
        following.follow(seq, root, space).expect("what was committed is there");
        assert!(rows_on(making) == rows_on(following), "turn {turn}");
        let said = |db: &Db<hardwood_sim::machine::Descriptor>| {
            let mut waiting: Vec<_> = db.space().queued().collect();
            waiting.sort_unstable();
            (db.store().end(), db.space().free().collect::<Vec<_>>(), waiting, db.dropped().collect::<Vec<_>>())
        };
        assert_eq!(said(making), said(following), "turn {turn}");
    }
}

fn write_on(db: &mut Db<hardwood_sim::machine::Descriptor>, drawn: &mut Drawn) {
    for _ in 0..300 {
        let tree: &[u8] = if drawn.below(2) == 0 { b"a" } else { b"b" };
        match drawn.below(4) {
            0 => {
                let _ = db.delete(tree, &key(drawn.below(500))).expect("a write is open");
            }
            _ => {
                let _ = db.put(tree, &key(drawn.below(500)), &[drawn.below(256) as u8; 90]).expect("a write is open");
            }
        }
    }
}

fn rows_on(db: &mut Db<hardwood_sim::machine::Descriptor>) -> Rows {
    let mut all = BTreeMap::new();
    for tree in db.trees(At::Newest).expect("it is read") {
        all.insert(tree.clone(), db.scan(At::Newest, &tree, &ALL, false, usize::MAX).expect("it is read"));
    }
    all
}
