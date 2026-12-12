//! Tracked reads against the commits after them: a read run again after a commit that answers otherwise recorded a
//! range the commit says it changed (`tracked.misses-nothing`), over reads and commits drawn from a seed.

use crate::between;

use std::ops::Bound;

use hardwood_kernel::tracked::{Ranges, dirty};
use hardwood_kernel::tree::{At, Db, Error, Layout, Range};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";

struct Drawn(u64);

impl Drawn {
    fn below(&mut self, bound: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % bound
    }

    fn tree(&mut self) -> Vec<u8> {
        [b"a", b"b", b"c"][self.below(3) as usize].to_vec()
    }

    fn key(&mut self) -> Vec<u8> {
        vec![b'k', b'0' + self.below(8) as u8]
    }

    fn bound(&mut self) -> Bound<Vec<u8>> {
        match self.below(3) {
            0 => Bound::Unbounded,
            1 => Bound::Included(self.key()),
            _ => Bound::Excluded(self.key()),
        }
    }

    fn range(&mut self) -> Range {
        (self.bound(), self.bound())
    }
}

/// One read, by what it asks.
#[derive(Clone, Debug)]
enum Read {
    Get(Vec<u8>, Vec<u8>),
    Scan(Vec<u8>, Range, bool, usize),
    Count(Vec<u8>, Range),
    Rank(Vec<u8>, Vec<u8>),
    Select(Vec<u8>, u64),
    Hash(Vec<u8>),
    Trees,
}

impl Read {
    fn drawn(drawn: &mut Drawn) -> Read {
        match drawn.below(7) {
            0 => Read::Get(drawn.tree(), drawn.key()),
            1 => Read::Scan(drawn.tree(), drawn.range(), drawn.below(2) == 0, drawn.below(4) as usize),
            2 => Read::Count(drawn.tree(), drawn.range()),
            3 => Read::Rank(drawn.tree(), drawn.key()),
            4 => Read::Select(drawn.tree(), drawn.below(6)),
            5 => Read::Hash(drawn.tree()),
            _ => Read::Trees,
        }
    }

    /// What it answers, as text: a tree that is not there is an answer too.
    fn ask(&self, db: &mut Db<Sim>) -> String {
        let answer = match self {
            Read::Get(tree, key) => format!("{:?}", db.get(At::Newest, tree, key)),
            Read::Scan(tree, range, backward, limit) => {
                format!("{:?}", db.scan(At::Newest, tree, range, *backward, *limit))
            }
            Read::Count(tree, range) => format!("{:?}", db.count(At::Newest, tree, range)),
            Read::Rank(tree, key) => format!("{:?}", db.rank(At::Newest, tree, key)),
            Read::Select(tree, n) => format!("{:?}", db.select(At::Newest, tree, *n)),
            Read::Hash(tree) => format!("{:?}", db.content_hash(At::Newest, tree)),
            Read::Trees => format!("{:?}", db.trees(At::Newest)),
        };
        answer.replace(&format!("{:?}", Error::NoSuchTree), "none")
    }
}

/// One commit of a few things a write can do, each drawn: what it says it changed.
fn commit(db: &mut Db<Sim>, drawn: &mut Drawn) -> Ranges {
    db.begin().expect("no write is open");
    for _ in 0..1 + drawn.below(3) {
        let tree = drawn.tree();
        let _ = match drawn.below(10) {
            0..=4 => db.put(&tree, &drawn.key(), &[b'v', drawn.below(3) as u8]).map(|_| ()),
            5 | 6 => db.delete(&tree, &drawn.key()).map(|_| ()),
            7 => db.delete_range(&tree, &drawn.range()).map(|_| ()),
            8 => db.drop_tree(&tree).map(|_| ()),
            _ => match drawn.below(3) {
                0 => db.create_tree(&tree, Layout::default()),
                1 => db.rename(&tree, &drawn.tree()),
                _ => db.swap(&tree, &drawn.tree()),
            },
        };
    }
    let changed = dirty(db.done().expect("a write is open"));
    db.commit().expect("it is committed");
    changed
}

// The kernel's own: the simulation that holds `tracked.misses-nothing` is the checks'.
#[test]
fn a_read_a_commit_changes_recorded_a_range_the_commit_says_it_changed() {
    let (mut changed, mut kept) = (0, 0);
    for seed in 1..=200u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        for _ in 0..8 {
            commit(&mut db, &mut drawn);
        }
        for step in 0..60 {
            let reads: Vec<Read> = (0..1 + drawn.below(4)).map(|_| Read::drawn(&mut drawn)).collect();
            db.track();
            let before: Vec<String> = reads.iter().map(|read| read.ask(&mut db)).collect();
            let recorded = db.tracked().expect("it was tracking");
            let dirtied = commit(&mut db, &mut drawn);
            let after: Vec<String> = reads.iter().map(|read| read.ask(&mut db)).collect();
            if before != after {
                assert!(
                    recorded.meets(&dirtied),
                    "seed {seed}, step {step}: {reads:?} answered {before:?} and then {after:?}, recorded \
                     {recorded:?}, and the commit said {dirtied:?}"
                );
                changed += 1;
            } else {
                kept += 1;
            }
        }
    }
    assert!(changed > 1000 && kept > 1000, "{changed} reads a commit changed, {kept} it did not");
}

/// Another process's commits, read from the journal with what each changed, after a number it has seen: a tracked
/// read it made before is met by the commit that changed what it read, and by no other. Once checkpoints have
/// trimmed the journal past a number, the commits after it are not all there, and it is told so.
#[test]
fn a_process_reads_the_commits_after_one_it_has_seen_with_what_each_changed() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::Machine;
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let (seen, ()) = writer.transact(|db| db.put(b"notes", b"a", b"1").map(|_| ())).expect("it is committed");
    let mut watcher = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    watcher.catch_up().expect("it follows");
    // What a watch read: the note `a`, and the notes from `m` on.
    watcher.tree().track();
    watcher.tree().get(At::Newest, b"notes", b"a").expect("read");
    watcher
        .tree()
        .scan(At::Newest, b"notes", &(Bound::Included(b"m".to_vec()), Bound::Unbounded), false, 10)
        .expect("read");
    let read = watcher.tree().tracked().expect("tracked");
    let (other, ()) = writer.transact(|db| db.put(b"notes", b"b", b"2").map(|_| ())).expect("it is committed");
    let (touching, ()) = writer.transact(|db| db.put(b"notes", b"n", b"3").map(|_| ())).expect("it is committed");
    // One larger than a record, of a tree a put makes.
    let (large, ()) = writer
        .transact(|db| {
            for n in 0..3u8 {
                db.put(b"blobs", &[n], &vec![n; 600 << 10])?;
            }
            Ok(())
        })
        .expect("it is committed");
    let changes = watcher.changes(seen).expect("read").expect("every commit after it is there");
    let numbers: Vec<_> = changes.iter().map(|(seq, _)| *seq).collect();
    assert_eq!(numbers, vec![other, touching, large]);
    let stale: Vec<_> = changes.iter().filter(|(_, changed)| changed.meets(&read)).map(|(seq, _)| *seq).collect();
    assert_eq!(stale, vec![touching], "only the commit that put into what was read");
    let mut names = Ranges::new();
    names.names((Bound::Unbounded, Bound::Unbounded));
    assert!(changes[2].1.meets(&names), "a tree made by a put is a name in the catalog");
    assert_eq!(watcher.changes(large).expect("read"), Some(Vec::new()));
    // Checkpoints trim the journal to the commit of the one before the newest: what came before is gone.
    for n in 0..3u8 {
        writer.transact(|db| db.put(b"notes", &[b'z', n], b"4").map(|_| ())).expect("it is committed");
        writer.checkpoint().expect("it is taken");
    }
    assert_eq!(watcher.changes(seen).expect("read"), None, "the journal no longer holds every commit after it");
}

/// A trim deletes whole segments, so the journal can begin inside a transaction of several records, its first
/// parts gone. The commits after one seen are then not all there if that transaction is among them: given what is
/// left of it, a watch would be told it changed less than it did.
#[test]
fn a_journal_that_begins_inside_a_commit_does_not_hold_that_commit() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::Machine;
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let (before, ()) = writer.transact(|db| db.put(b"notes", b"a", b"1").map(|_| ())).expect("it is committed");
    let mut watcher = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    // Never trimmed, the journal holds every commit from the database's first, its epoch's, after the epoch's own
    // record.
    let all = watcher.changes(hardwood_format::seq::Seq::NONE).expect("read").expect("every commit is there");
    assert_eq!(all.last().map(|(seq, _)| *seq), Some(before));
    // Larger than a record: its first part puts into `early`, its last into `late`.
    let (large, ()) = writer
        .transact(|db| {
            db.put(b"early", b"k", &[1; 600 << 10])?;
            for n in 0..3u8 {
                db.put(b"blobs", &[n], &vec![n; 600 << 10])?;
            }
            db.put(b"late", b"k", b"v").map(|_| ())
        })
        .expect("it is committed");
    let mut early = Ranges::new();
    early.tree(b"early");
    let whole = watcher.changes(before).expect("read").expect("every commit after it is there");
    assert!(whole[0].0 == large && whole[0].1.meets(&early), "read whole, the large commit changed `early`");
    // A checkpoint of it keeps the journal from its record, and the next trims below that: the segments of its
    // first parts are deleted.
    writer.checkpoint().expect("it is taken");
    let (after, ()) = writer.transact(|db| db.put(b"notes", b"b", b"2").map(|_| ())).expect("it is committed");
    writer.checkpoint().expect("it is taken");
    let read = watcher.changes(before).expect("read");
    assert!(
        read.is_none(),
        "the journal begins inside {large:?}, so the commits after {before:?} are not all there; answered {:?}",
        read.map(|changes| changes.iter().map(|(seq, changed)| (*seq, changed.meets(&early))).collect::<Vec<_>>())
    );
    // From the large commit on, what is there is whole.
    let numbers: Vec<_> =
        watcher.changes(large).expect("read").expect("it is there").iter().map(|(seq, _)| *seq).collect();
    assert_eq!(numbers, vec![after]);
}

/// A journal trimmed to begin at a checkpoint's record, at the end of a transaction, has whole every commit from its
/// first on, and none before. The commits after one seen are said if every one of them is there, and only then.
#[test]
fn the_commits_after_one_are_said_only_if_the_journal_holds_every_one() {
    use hardwood_format::journal::{Kind, Record};
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::{Journal, LEAST};
    use hardwood_sim::machine::{Machine, Name};
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let mut commits = vec![writer.lock_file().committed()];
    let mut put = |writer: &mut Hold<_>, key: &[u8], len: usize| {
        let (seq, ()) = writer.transact(|db| db.put(b"notes", key, &vec![1; len]).map(|_| ())).expect("committed");
        commits.push(seq);
    };
    put(&mut writer, b"a", 10);
    // A put whose record is a segment's but for ten bytes, less than any record: a header, a commit's fields, and the
    // put of a tree of five bytes, a key of one and the value. It begins a segment, and the checkpoint's record after it
    // begins the next.
    put(&mut writer, b"b", Record::MOST - 10 - (40 + 24 + (1 + 9 + 5 + 4)));
    writer.checkpoint().expect("it is taken");
    // Two checkpoints more trim the journal to the one before the newest, whose record is in the segment of the first.
    for key in [b"c", b"d"] {
        put(&mut writer, key, 10);
        writer.checkpoint().expect("it is taken");
    }
    put(&mut writer, b"e", 10);
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let first = journal.read().next(&mut process).expect("it is read").map(|(_, record)| record.kind);
    assert!(matches!(first, Some(Kind::Checkpoint { .. })), "{first:?}");
    assert!(!machine.names().contains(&Name::Segment(1)), "the put's segment is trimmed");
    let mut watcher = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let mut said = 0;
    for (at, after) in commits.iter().enumerate() {
        let Some(changes) = watcher.changes(*after).expect("read") else { continue };
        let numbers: Vec<_> = changes.iter().map(|(seq, _)| *seq).collect();
        assert_eq!(numbers, commits[at + 1..], "after {after:?}");
        said += 1;
    }
    // From the large put on, every commit after is there.
    assert_eq!(said, 4, "{commits:?}");
}

/// Another process commits and checkpoints at each call of a reading in turn, so that the journal may be trimmed past
/// every commit the reading is to say before it is opened. What is said is every commit after the one asked about, up
/// to one no older than the newest committed when the reading began, or nothing: never a list that leaves one out.
#[test]
fn a_reading_trimmed_under_says_every_commit_after_or_none() {
    use std::cell::RefCell;
    use std::rc::Rc;

    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_kernel::system::System;
    use hardwood_sim::machine::Machine;
    let mut none = 0;
    for at in 0.. {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let (asked, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        let (seen, ()) = maker.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
        let process = between::process(&machine);
        let me = process.me();
        let mut reader = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        let commits = Rc::new(RefCell::new(vec![seen]));
        let made = Rc::clone(&commits);
        let answer = Rc::new(RefCell::new(None));
        let into = Rc::clone(&answer);
        let more = between::between(
            me,
            at,
            move || {
                for n in 0..4u8 {
                    let (seq, ()) =
                        maker.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("committed");
                    made.borrow_mut().push(seq);
                    maker.checkpoint().expect("it is taken");
                }
            },
            || *into.borrow_mut() = Some(reader.changes(asked)),
        );
        let answer = answer.borrow_mut().take().expect("it was read");
        let commits = commits.borrow();
        match answer.expect("a reading trimmed under is answered") {
            None => none += 1,
            Some(changes) => {
                let numbers: Vec<_> = changes.iter().map(|(seq, _)| *seq).collect();
                assert!(!numbers.is_empty() && commits.starts_with(&numbers), "at {at}: {numbers:?} of {commits:?}");
            }
        }
        if !more {
            break;
        }
    }
    assert!(none > 0, "no reading was trimmed under");
}

/// Where `changed_since(range, S)` says no, the range holds what it held at S, after leaves emptied, ranges cut
/// out, trees dropped, made again, named again and swapped (`stamp.covers-change`): over commits drawn from a seed,
/// each held, and every range asked of each held one.
#[test]
fn where_changed_since_says_no_the_range_holds_what_it_held() {
    let (mut unchanged, mut asked) = (0, 0);
    for seed in 1..=60u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        // Enough rows that trees have branches, and leaves that are left alone.
        db.begin().expect("no write is open");
        for tree in [b"a", b"b", b"c"] {
            for n in 0..400u32 {
                db.put(tree, format!("k{n:04}").as_bytes(), &[7; 30]).expect("it is put");
            }
        }
        db.commit().expect("it is committed");
        let mut held = Vec::new();
        for _ in 0..12 {
            held.push((db.hold(), db.seq(At::Newest).expect("it is there")));
            db.begin().expect("no write is open");
            for _ in 0..1 + drawn.below(4) {
                let tree = drawn.tree();
                let key = format!("k{:04}", drawn.below(400)).into_bytes();
                let _ = match drawn.below(12) {
                    0..=5 => db.put(&tree, &key, &[drawn.below(9) as u8; 30]).map(|_| ()),
                    6 | 7 => db.delete(&tree, &key).map(|_| ()),
                    8 => {
                        let end = format!("k{:04}", drawn.below(400)).into_bytes();
                        db.delete_range(&tree, &(Bound::Included(key), Bound::Excluded(end))).map(|_| ())
                    }
                    9 => db.drop_tree(&tree).map(|_| ()),
                    10 => db.rename(&tree, &drawn.tree()),
                    _ => db.swap(&tree, &drawn.tree()),
                };
            }
            db.commit().expect("it is committed");
        }
        for (handle, since) in &held {
            for tree in [b"a", b"b", b"c"] {
                for _ in 0..6 {
                    let start = format!("k{:04}", drawn.below(400)).into_bytes();
                    let end = format!("k{:04}", drawn.below(400)).into_bytes();
                    let range = (Bound::Included(start), Bound::Included(end));
                    asked += 1;
                    if db.changed_since(At::Newest, tree, &range, *since).expect("it answers") {
                        continue;
                    }
                    unchanged += 1;
                    let then = db.scan(At::Held(*handle), tree, &range, false, usize::MAX);
                    let now = db.scan(At::Newest, tree, &range, false, usize::MAX);
                    assert_eq!(then, now, "seed {seed}: {tree:?} {range:?} since {since:?} said unchanged");
                }
            }
        }
    }
    // It says no often enough to be worth asking, and not always.
    assert!(unchanged > asked / 10 && unchanged < asked, "{unchanged} of {asked} said unchanged");
}

/// A name among enough trees that the catalog has many leaves, some of them never made: long, so that a leaf holds few,
/// and long before it differs, so that a branch does too, and the catalog has three levels.
fn named(n: u64) -> Vec<u8> {
    format!("{} tree {n:03}", "-".repeat(400)).into_bytes()
}

/// What a tree's name says at a commit: whether it is there, which tree it is, and every row it holds.
type Named = (Result<Option<hardwood_format::seq::Seq>, Error>, Result<Vec<(Vec<u8>, Vec<u8>)>, Error>);

fn as_named(db: &mut Db<Sim>, at: At, name: &[u8]) -> Named {
    let all = (Bound::Unbounded, Bound::Unbounded);
    (db.made(at, name), db.scan(at, name, &all, false, usize::MAX))
}

/// Where `changed_since` says no of a tree that is not there or holds nothing, or `names_changed_since` of a range of
/// names, what they name is as it was at S: the same trees, each the one it was, holding what it held. Over hundreds of
/// trees, made, emptied, dropped, named again and swapped by commits drawn from a seed, then dropped from the last
/// down, one a commit, so that the catalog's root is left one child at each level in turn and gives way to it, kept as
/// it lies. Each commit held is asked of names against commits before it. A name's entry in the catalog is the unit;
/// the catalog is many leaves, so most names are not written again.
#[test]
fn where_the_catalog_says_no_the_names_hold_what_they_held() {
    let (mut unchanged, mut asked) = (0, 0);
    let all = (Bound::Unbounded, Bound::Unbounded);
    for seed in 1..=12u64 {
        let mut drawn = Drawn(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        // Every other name is made, with one row; the rest are not there.
        for n in (0..300).step_by(2) {
            db.put(&named(n), b"k", b"v").expect("it is put");
        }
        db.commit().expect("it is committed");
        let mut held = vec![(db.hold(), db.seq(At::Newest).expect("it is there"))];
        for _ in 0..12 {
            db.begin().expect("no write is open");
            for _ in 0..1 + drawn.below(3) {
                let (tree, other) = (named(drawn.below(300)), named(drawn.below(300)));
                let _ = match drawn.below(6) {
                    0 | 1 => db.put(&tree, b"k", &[drawn.below(9) as u8]).map(|_| ()),
                    2 => db.delete(&tree, b"k").map(|_| ()),
                    3 => db.drop_tree(&tree).map(|_| ()),
                    4 => db.rename(&tree, &other),
                    _ => db.swap(&tree, &other),
                };
            }
            db.commit().expect("it is committed");
            held.push((db.hold(), db.seq(At::Newest).expect("it is there")));
        }
        for n in (drawn.below(40)..300).rev() {
            db.begin().expect("no write is open");
            if db.drop_tree(&named(n)).expect("it is dropped or not there") {
                db.commit().expect("it is committed");
                held.push((db.hold(), db.seq(At::Newest).expect("it is there")));
            } else {
                db.abort().expect("it is given up");
            }
        }
        for at in 1..held.len() {
            let now = held[at].0;
            for _ in 0..2 {
                let (then, since) = held[drawn.below(at as u64) as usize];
                let same = |db: &mut Db<Sim>, n: u64| {
                    let (was, is) = (as_named(db, At::Held(then), &named(n)), as_named(db, At::Held(now), &named(n)));
                    assert_eq!(was, is, "seed {seed}: {n} at {at} since {since:?} said unchanged");
                };
                for _ in 0..10 {
                    let n = drawn.below(300);
                    asked += 1;
                    if !db.changed_since(At::Held(now), &named(n), &all, since).expect("it answers") {
                        unchanged += 1;
                        same(&mut db, n);
                    }
                }
                for _ in 0..3 {
                    let first = drawn.below(300);
                    let last = (first + drawn.below(30)).min(299);
                    let names = (Bound::Included(named(first)), Bound::Included(named(last)));
                    asked += 1;
                    if !db.names_changed_since(At::Held(now), &names, since).expect("it answers") {
                        unchanged += 1;
                        (first..=last).for_each(|n| same(&mut db, n));
                    }
                }
            }
        }
    }
    // It says no often enough to be worth asking, and not always.
    assert!(unchanged > asked / 10 && unchanged < asked, "{unchanged} of {asked} said unchanged");
}

/// A change made inside a write.
type Change = fn(&mut Db<Sim>);

/// A tree that is not there, or holds nothing, is answered by its name's entry: unchanged while no commit writes the
/// catalog's leaf that holds it, changed once one makes it, empties it, drops it, or names another as it. And inside
/// the open write, a name it touched has changed.
#[test]
fn a_tree_that_is_not_there_or_holds_nothing_is_answered_by_its_name() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.begin().expect("no write is open");
    for n in (0..300).step_by(2) {
        db.put(&named(n), b"k", b"v").expect("it is put");
    }
    db.delete(&named(298), b"k").expect("it is deleted");
    db.commit().expect("it is committed");
    let since = db.seq(At::Newest).expect("it is there");
    let far = |db: &mut Db<Sim>| {
        db.begin().expect("no write is open");
        db.put(&named(0), b"k", b"w").expect("it is put");
        db.commit().expect("it is committed");
    };
    far(&mut db);
    assert_eq!(db.changed_since(At::Newest, &named(299), &all, since), Ok(false), "never made");
    assert_eq!(db.changed_since(At::Newest, &named(298), &all, since), Ok(false), "holds nothing");
    let ends = (Bound::Included(named(290)), Bound::Unbounded);
    assert_eq!(db.names_changed_since(At::Newest, &ends, since), Ok(false), "the names past 290");
    let changes: [(&str, Change); 4] = [
        ("made", |db| db.put(&named(299), b"k", b"v").map(|_| ()).expect("it is put")),
        ("emptied", |db| db.delete(&named(296), b"k").map(|_| ()).expect("it is deleted")),
        ("dropped", |db| db.drop_tree(&named(298)).map(|_| ()).expect("it is dropped")),
        ("named", |db| db.rename(&named(294), &named(297)).expect("it is named again")),
    ];
    for (what, change) in changes {
        let since = db.seq(At::Newest).expect("it is there");
        db.begin().expect("no write is open");
        change(&mut db);
        assert_eq!(db.names_changed_since(At::Writing, &ends, since), Ok(true), "{what}, in the write");
        db.commit().expect("it is committed");
        far(&mut db);
        assert_eq!(db.names_changed_since(At::Newest, &ends, since), Ok(true), "{what}");
    }
    assert_eq!(db.changed_since(At::Newest, &named(299), &all, since), Ok(true), "made since");
    assert_eq!(db.changed_since(At::Newest, &named(298), &all, since), Ok(true), "dropped since");
}

/// Once every tree is dropped the catalog names nothing, and a tree there before is answered changed.
#[test]
fn a_tree_dropped_with_every_other_has_changed() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    let since = db.seq(At::Newest).expect("it is there");
    db.begin().expect("no write is open");
    db.drop_tree(b"t").expect("it is dropped");
    db.commit().expect("it is committed");
    assert_eq!(db.trees(At::Newest), Ok(vec![]));
    assert_eq!(db.changed_since(At::Newest, b"t", &all, since), Ok(true));
    assert_eq!(db.names_changed_since(At::Newest, &all, since), Ok(true));
}

/// A scan that stops at its limit recorded what it passed over and no more: a key put past the last it read does not
/// meet it, one put among what it read does, and one that read to the end of its range recorded all of it.
#[test]
fn a_scan_that_stops_early_recorded_only_what_it_passed_over() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for key in [b"a", b"c", b"e", b"g"] {
        db.put(b"t", key, b"v").expect("it is put");
    }
    db.commit().expect("it is committed");
    let put = |key: &[u8]| {
        let mut dirtied = Ranges::new();
        dirtied.key(b"t", key);
        dirtied
    };
    let all = (Bound::Unbounded, Bound::Unbounded);
    for (backward, among, past) in [(false, b"b", b"f"), (true, b"f", b"b")] {
        db.track();
        assert_eq!(db.scan(At::Newest, b"t", &all, backward, 2).map(|rows| rows.len()), Ok(2));
        let read = db.tracked().expect("tracked");
        assert!(read.meets(&put(among)), "backward {backward}: a key among what it read");
        assert!(!read.meets(&put(past)), "backward {backward}: a key past the last it read, {read:?}");
    }
    // Stopped at its limit with exactly as many as there were, it read to the last and no further.
    db.track();
    assert_eq!(db.scan(At::Newest, b"t", &all, false, 4).map(|rows| rows.len()), Ok(4));
    let read = db.tracked().expect("tracked");
    assert!(!read.meets(&put(b"h")), "{read:?}");
    // With room to spare, it read the whole range.
    db.track();
    assert_eq!(db.scan(At::Newest, b"t", &all, false, 5).map(|rows| rows.len()), Ok(4));
    let read = db.tracked().expect("tracked");
    assert!(read.meets(&put(b"h")), "{read:?}");
}

/// A scan its closure stops recorded what it passed over, up to the key it was stopped at; one it does not stop
/// recorded its whole range; and a value given to a closure recorded its key, found or not, the closure called for
/// one that is there and not for one that is not.
#[test]
fn a_scan_a_closure_stops_recorded_up_to_the_key_it_stopped_at() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for key in [b"a", b"c", b"e", b"g"] {
        db.put(b"t", key, key).expect("it is put");
    }
    db.commit().expect("it is committed");
    let put = |key: &[u8]| {
        let mut dirtied = Ranges::new();
        dirtied.key(b"t", key);
        dirtied
    };
    let all = (Bound::Unbounded, Bound::Unbounded);
    for (backward, second, among, past) in [(false, b"c", b"b", b"d"), (true, b"e", b"f", b"d")] {
        db.track();
        let mut given = Vec::new();
        db.scan_with(At::Newest, b"t", &all, backward, &mut |key, value| {
            assert_eq!(key, value);
            given.push(key.to_vec());
            key != second
        })
        .expect("it is scanned");
        assert_eq!(given.len(), 2, "backward {backward}: given {given:?}, and none after it stopped");
        let read = db.tracked().expect("tracked");
        assert!(read.meets(&put(among)), "backward {backward}: a key among what it read");
        assert!(read.meets(&put(second)), "backward {backward}: the key it stopped at");
        assert!(!read.meets(&put(past)), "backward {backward}: a key past the one it stopped at, {read:?}");
        // Not stopped, it read the whole range.
        db.track();
        db.scan_with(At::Newest, b"t", &all, backward, &mut |_, _| true).expect("it is scanned");
        let read = db.tracked().expect("tracked");
        assert!(read.meets(&put(b"h")) && read.meets(&put(b"0")), "backward {backward}: {read:?}");
    }
    for (key, there) in [(b"c", true), (b"d", false)] {
        db.track();
        let mut called = 0;
        let got = db.get_with(At::Newest, b"t", key, |value| {
            called += 1;
            value.to_vec()
        });
        assert_eq!((got, called), (Ok(there.then(|| key.to_vec())), u8::from(there)));
        let read = db.tracked().expect("tracked");
        assert!(read.meets(&put(key)) && !read.meets(&put(b"e")), "{read:?}");
    }
}

/// Keys asked for together recorded each key asked for, there or not, and no key between them; and keys refused for
/// their order recorded no key.
#[test]
fn keys_asked_for_together_recorded_each_key_and_none_between() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for key in [b"a", b"c", b"e", b"g"] {
        db.put(b"t", key, key).expect("it is put");
    }
    db.commit().expect("it is committed");
    let put = |key: &[u8]| {
        let mut dirtied = Ranges::new();
        dirtied.key(b"t", key);
        dirtied
    };
    db.track();
    let mut answers = Vec::new();
    db.get_many_with(At::Newest, b"t", &[b"a", b"d", b"g"], &mut |nth, value| {
        answers.push((nth, value.map(<[u8]>::to_vec)));
    })
    .expect("they are got");
    assert_eq!(answers, [(0, Some(b"a".to_vec())), (1, None), (2, Some(b"g".to_vec()))]);
    let read = db.tracked().expect("tracked");
    for key in [b"a", b"d", b"g"] {
        assert!(read.meets(&put(key)), "a key asked for, {read:?}");
    }
    for key in [b"b", b"c", b"e", b"h"] {
        assert!(!read.meets(&put(key)), "a key not asked for, {read:?}");
    }
    db.track();
    let refused = db.get_many_with(At::Newest, b"t", &[b"g", b"a"], &mut |nth, _| panic!("key {nth} answered"));
    assert_eq!(refused, Err(Error::OutOfOrder));
    let read = db.tracked().expect("tracked");
    assert!(!read.meets(&put(b"a")) && !read.meets(&put(b"g")), "{read:?}");
}

/// A range that ends at a key, or begins at it, has changed when that key alone changed: wherever the key lies
/// among the branches, the first of a leaf and so a separator included. One that ends just before it may not have.
#[test]
fn a_change_at_the_end_or_the_start_of_a_range_is_seen() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let key = |n: u32| format!("k{n:04}").into_bytes();
    db.begin().expect("no write is open");
    for n in 0..600 {
        db.put(b"t", &key(n), &[7; 40]).expect("it is put");
    }
    db.commit().expect("it is committed");
    let mut said_no = 0;
    for n in (10..590).step_by(3) {
        let since = db.seq(At::Newest).expect("it is there");
        db.begin().expect("no write is open");
        db.put(b"t", &key(n), &[8; 40]).expect("it is put");
        db.commit().expect("it is committed");
        let ending = (Bound::Included(key(n - 10)), Bound::Included(key(n)));
        let starting = (Bound::Included(key(n)), Bound::Included(key(n + 10)));
        assert_eq!(db.changed_since(At::Newest, b"t", &ending, since), Ok(true), "a range ending at {n}");
        assert_eq!(db.changed_since(At::Newest, b"t", &starting, since), Ok(true), "a range beginning at {n}");
        // Far from it, in leaves the commit did not write, nothing changed, and it is said so.
        let far = (Bound::Included(key((n + 300) % 600)), Bound::Excluded(key((n + 300) % 600 + 5)));
        said_no += usize::from(db.changed_since(At::Newest, b"t", &far, since) == Ok(false));
    }
    assert!(said_no > 100, "only {said_no} ranges far from the change were said unchanged");
}

/// A yes is owed: a value changed in one leaf moves no key, so a range in another leaf under the same branch has
/// not changed, and it is said so every time. The tree is three levels, so the leaf's branch is written under an
/// entry of the root: that entry's interval is kept as it was read, the branch still covering the keys it covered
/// (`Db::kept`), where one that moved with its page would answer yes for every range under the branch.
#[test]
fn a_change_in_one_leaf_is_not_said_of_another_leaf_under_its_branch() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let key = |n: u32| format!("k{n:06}").into_bytes();
    const ROWS: u32 = 20_000;
    db.begin().expect("no write is open");
    for n in 0..ROWS {
        db.put(b"t", &key(n), &[7; 40]).expect("it is put");
    }
    db.commit().expect("it is committed");
    for n in (100..ROWS - 400).step_by(487) {
        let since = db.seq(At::Newest).expect("it is there");
        db.begin().expect("no write is open");
        db.put(b"t", &key(n), &[8; 40]).expect("it is put");
        db.commit().expect("it is committed");
        let there = (Bound::Included(key(n)), Bound::Included(key(n)));
        assert_eq!(db.changed_since(At::Newest, b"t", &there, since), Ok(true), "the key changed, {n}");
        // More rows on than a leaf holds, and far fewer than a branch covers.
        let beside = (Bound::Included(key(n + 200)), Bound::Excluded(key(n + 205)));
        assert_eq!(db.changed_since(At::Newest, b"t", &beside, since), Ok(false), "a leaf beside {n}'s");
    }
}

/// A range that ends before the first key of a leaf is not changed by a change of that key, the leaf being one the
/// range does not reach.
#[test]
fn a_change_of_the_key_a_range_ends_before_is_not_in_it() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let key = |n: u32| format!("k{n:04}").into_bytes();
    db.begin().expect("no write is open");
    for n in 0..600 {
        db.put(b"t", &key(n), &[7; 40]).expect("it is put");
    }
    db.commit().expect("it is committed");
    let mut said_no = 0;
    for n in 10..600 {
        let since = db.seq(At::Newest).expect("it is there");
        db.begin().expect("no write is open");
        db.put(b"t", &key(n), &[8; 40]).expect("it is put");
        db.commit().expect("it is committed");
        let before = (Bound::Included(key(n - 5)), Bound::Excluded(key(n)));
        said_no += usize::from(db.changed_since(At::Newest, b"t", &before, since) == Ok(false));
    }
    // The keys that begin a leaf, all but those whose leaf's separator is shorter than they are.
    assert!(said_no >= 4, "only {said_no} ranges that end where a changed leaf begins were said unchanged");
}

/// Keys deleted one by one, until leaves hold nothing and go: a range of what was there is changed, whichever entry
/// their keys fall to, the next one's too where what went was a branch's first.
#[test]
fn keys_deleted_one_by_one_are_seen_by_the_stamps() {
    let key = |n: u32| format!("k{n:05}").into_bytes();
    // Every length at the front, one of which is of just the first leaf's rows, and runs in the middle.
    let front = (1..140).map(|len| (600_u32, 0_u32, len));
    let within = [(600, 1, 290), (600, 70, 75), (600, 300, 290), (9000, 0, 290), (9000, 2500, 290), (9000, 6000, 75)];
    for (rows, start, len) in front.chain(within) {
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..rows {
            db.put(b"t", &key(n), &[7; 40]).expect("it is put");
        }
        db.commit().expect("it is committed");
        let since = db.seq(At::Newest).expect("it is there");
        db.begin().expect("no write is open");
        for n in start..start + len {
            assert_eq!(db.delete(b"t", &key(n)), Ok(true));
        }
        db.commit().expect("it is committed");
        for n in (start..start + len).step_by(5) {
            let range = (Bound::Included(key(n)), Bound::Included(key(n)));
            let changed = db.changed_since(At::Newest, b"t", &range, since);
            assert_eq!(changed, Ok(true), "{rows} rows, {len} from {start}: the key {n} was there");
        }
    }
}

/// A writer killed at each call of a commit: what is read of the journal is of the commits published, and not one
/// whose record is there and whose number is not.
#[test]
fn a_record_past_the_committed_number_is_not_read_as_a_commit() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::{Machine, Process};
    use hardwood_sim::schedule::{self, Deaths, Ended, Part};
    let (mut unpublished, mut published) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let mut watcher = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let (seen, ()) = watcher.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        let part: Part = Box::new(|process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        let died = matches!(outcome.ended.values().next().expect("it ran"), Ended::Died(_));
        let committed = watcher.lock_file().committed();
        let whole = {
            let mut process = machine.process();
            let mut journal = hardwood_kernel::journal::Journal::open(&mut process, WHICH, LEAST).expect("found");
            let mut reading = journal.read();
            let mut newest = seen;
            while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
                if let hardwood_format::journal::Kind::Commit { seq, .. } = record.kind {
                    newest = newest.max(seq);
                }
            }
            newest
        };
        let changes = watcher.changes(seen).expect("read").expect("every commit after it is there");
        let newest = changes.last().map_or(seen, |(seq, _)| *seq);
        assert_eq!(newest, committed, "killed at call {call}");
        unpublished += usize::from(whole > committed);
        published += usize::from(committed > seen);
        if !died {
            break;
        }
    }
    assert!(unpublished > 0 && published > 0, "{unpublished} with a record unpublished, {published} published");
}

/// A tree made, or swapped in, by the commit asked about and left alone after is unchanged since it: what changed
/// it is that commit, not one after.
#[test]
fn a_tree_made_or_swapped_by_the_commit_asked_about_is_unchanged_since_it() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.begin().expect("no write is open");
    db.put(b"made", b"k", b"v").expect("it is put");
    db.put(b"other", b"k", b"w").expect("it is put");
    db.commit().expect("it is committed");
    let made = db.seq(At::Newest).expect("it is there");
    db.begin().expect("no write is open");
    db.swap(b"made", b"other").expect("both are there");
    db.commit().expect("it is committed");
    let swapped = db.seq(At::Newest).expect("it is there");
    db.begin().expect("no write is open");
    db.put(b"elsewhere", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    assert_eq!(db.changed_since(At::Newest, b"made", &all, swapped), Ok(false));
    assert_eq!(db.changed_since(At::Newest, b"made", &all, made), Ok(true), "swapped after");
    assert_eq!(db.changed_since(At::Newest, b"elsewhere", &all, swapped), Ok(true), "made after");
    let since_made = db.seq(At::Newest).expect("it is there");
    assert_eq!(db.changed_since(At::Newest, b"elsewhere", &all, since_made), Ok(false), "made by it");
}

/// A consumer whose cursor is registered keeps the journal after it through checkpoints, up to the feed's cap: it
/// reads every commit after its cursor, where without one, or past the cap, it is told the journal no longer holds
/// them.
#[test]
fn a_registered_cursor_keeps_the_journal_after_it_up_to_the_cap() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::Machine;
    // Commits of a segment or more each, a checkpoint after every one: the journal is trimmed as far as it may be.
    let run = |registered: bool, cap: Option<u64>| {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        if let Some(cap) = cap {
            hold.set_feed_cap(cap);
        }
        let (cursor, ()) = hold.transact(|db| db.put(b"t", b"first", b"v").map(|_| ())).expect("it is committed");
        if registered {
            hold.transact(|db| db.advance(b"projection", None, cursor)).expect("it is committed");
        }
        for n in 0..4u8 {
            hold.transact(|db| {
                for part in 0..3u8 {
                    db.put(b"t", &[n, part], &vec![n; 600 << 10])?;
                }
                Ok(())
            })
            .expect("it is committed");
            hold.checkpoint().expect("it is taken");
        }
        hold.changes(cursor).expect("read").map(|changes| changes.len())
    };
    assert_eq!(run(false, None), None, "nothing keeps it: trimmed past the commit after it");
    assert_eq!(run(true, None), Some(5), "the cursor keeps every commit after it, its own advance among them");
    assert_eq!(run(true, Some(1)), None, "past the cap, the consumer is told so");
}

/// A read of no keys records its tree's name all the same: its answer is of the tree being there and of its layout,
/// which a make and a swap change.
#[test]
fn a_read_of_no_keys_is_met_by_what_changes_its_tree() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let summed = Layout { sum: Some(hardwood_kernel::tree::Field { at: 0, width: 1 }), ..Layout::default() };
    db.begin().expect("no write is open");
    db.create_tree(b"summed", summed).expect("it is made");
    db.put(b"plain", b"k", b"v").expect("it is put");
    db.commit().expect("it is committed");
    let none = (Bound::Excluded(b"k".to_vec()), Bound::Excluded(b"k".to_vec()));
    // A sum of no keys of a tree that keeps none, and a scan of none of a tree not there.
    db.track();
    assert_eq!(db.sum(At::Newest, b"plain", &none), Err(Error::NoSuchSummary));
    assert_eq!(db.scan(At::Newest, b"later", &(Bound::Unbounded, Bound::Unbounded), false, 0), Ok(Vec::new()));
    let read = db.tracked().expect("tracked");
    db.begin().expect("no write is open");
    db.swap(b"plain", b"summed").expect("both are there");
    let swapped = dirty(db.done().expect("a write is open"));
    db.commit().expect("it is committed");
    assert_eq!(db.sum(At::Newest, b"plain", &none), Ok(0), "the answer changed");
    assert!(read.meets(&swapped), "{read:?} against {swapped:?}");
    db.begin().expect("no write is open");
    db.put(b"later", b"k", b"v").expect("it is put");
    let later = dirty(db.done().expect("a write is open"));
    db.commit().expect("it is committed");
    assert!(read.meets(&later), "a tree made where a read found none");
}

/// A range delete that cuts whole leaves out leaves their keys to a neighbour whose page it does not write: that
/// entry's interval moves, and a range among the cut keys has changed since. At every start, and lengths that cut
/// one key, a few, and many leaves.
#[test]
fn a_range_delete_that_cuts_whole_leaves_is_seen_by_the_stamps() {
    let key = |n: u32| format!("key/{n:05}").into_bytes();
    for start in 0..600 {
        for len in [1, 7, 40, 90, 200] {
            let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
            db.begin().expect("no write is open");
            for n in 0..600 {
                db.put(b"t", &key(n), &[7; 40]).expect("it is put");
            }
            db.commit().expect("it is committed");
            let since = db.seq(At::Newest).expect("it is there");
            let end = (start + len).min(600);
            db.begin().expect("no write is open");
            db.delete_range(b"t", &(Bound::Included(key(start)), Bound::Excluded(key(end)))).expect("it is deleted");
            db.commit().expect("it is committed");
            for n in [start, (start + end) / 2, end - 1] {
                let one = (Bound::Included(key(n)), Bound::Included(key(n)));
                assert_eq!(db.changed_since(At::Newest, b"t", &one, since), Ok(true), "cut {start}..{end}, key {n}");
            }
        }
    }
}

/// The feed's cap shortens only what is kept for the cursors, never what the checkpoints keep: with a cap of no
/// segments, the previous checkpoint's segment and every commit after it are still there, and a recovery that falls
/// back to it comes to the newest commit.
#[test]
fn the_feed_cap_never_trims_what_the_checkpoints_keep() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_kernel::system::System;
    use hardwood_sim::machine::Machine;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    hold.set_feed_cap(0);
    let (first, ()) = hold.transact(|db| db.put(b"t", b"first", b"v").map(|_| ())).expect("it is committed");
    hold.transact(|db| db.advance(b"projection", None, first)).expect("it is committed");
    let mut last = first;
    for round in 0..2u8 {
        for n in 0..12u8 {
            last = hold.transact(|db| db.put(b"t", &[round, n], &vec![n; 300 << 10]).map(|_| ())).expect("committed").0;
        }
        hold.checkpoint().expect("it is taken");
    }
    let (_, previous) = hold.lock_file().checkpoint_places();
    let kept = hold.system().segments().expect("listed");
    assert!(
        kept.contains(&previous.segment),
        "the previous checkpoint's segment {} is kept: {kept:?}",
        previous.segment
    );
    // The newest checkpoint's tree, damaged: recovery falls back to the previous and replays to the newest commit.
    let words = hold.lock_file().words(hold.lock_file().state().in_use);
    let root = words.catalog.expect("it has trees").0.page.get();
    let rows = hold.tree().scan(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX);
    let mut data = machine.process().data().expect("it is there");
    hardwood_kernel::system::File::write(&mut data, root * 4096 + 100, &[0xEE; 8]).expect("it is written");
    hardwood_kernel::system::File::sync(&mut data).expect("it syncs");
    drop(hold);
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back and recovers");
    assert_eq!(opened.lock_file().committed(), last);
    assert_eq!(opened.tree().scan(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX), rows);
}

/// A cursor keeps the journal from before the first commit after it, so that a commit of several records, its
/// first parts in segments a checkpoint would delete, is read whole: a consumer within the cap is given it, and is
/// not sent to rebuild.
#[test]
fn a_cursor_keeps_the_whole_of_the_commit_after_it() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::Machine;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    // The consumer's cursor is the commit that stores it: the next commit is the first after it.
    let (cursor, ()) = hold
        .transact(|db| {
            let seq = db.seq(At::Writing)?;
            db.advance(b"projection", None, seq)
        })
        .expect("it is committed");
    let (large, ()) = hold
        .transact(|db| {
            db.put(b"early", b"k", &[1; 600 << 10])?;
            for n in 0..3u8 {
                db.put(b"blobs", &[n], &vec![n; 600 << 10])?;
            }
            Ok(())
        })
        .expect("it is committed");
    hold.checkpoint().expect("it is taken");
    let (after, ()) = hold.transact(|db| db.put(b"notes", b"b", b"2").map(|_| ())).expect("it is committed");
    hold.checkpoint().expect("it is taken");
    let mut early = Ranges::new();
    early.tree(b"early");
    let changes = hold.changes(cursor).expect("read").expect("the cursor is within the cap: it is not sent back");
    let numbers: Vec<_> = changes.iter().map(|(seq, _)| *seq).collect();
    assert_eq!(numbers, vec![large, after]);
    assert!(changes[0].1.meets(&early), "the large commit is read whole");
}

/// A cursor keeps the journal from before the first commit after it and no further back: the segments of commits
/// before it are deleted as the checkpoints allow.
#[test]
fn a_cursor_keeps_nothing_before_the_commit_after_it() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_kernel::system::System;
    use hardwood_sim::machine::Machine;
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    // Commits in segments of their own, before the cursor.
    for n in 0..6u8 {
        hold.transact(|db| db.put(b"old", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
    }
    let (cursor, ()) = hold
        .transact(|db| {
            let seq = db.seq(At::Writing)?;
            db.advance(b"projection", None, seq)
        })
        .expect("it is committed");
    let head = *hold.system().segments().expect("listed").first().expect("there is one");
    for n in 0..2u8 {
        hold.transact(|db| db.put(b"notes", &[n], b"v").map(|_| ())).expect("it is committed");
        hold.checkpoint().expect("it is taken");
    }
    let kept = hold.system().segments().expect("listed");
    assert!(kept.first().is_some_and(|first| *first > head + 4), "the old commits' segments are deleted: {kept:?}");
    assert!(hold.changes(cursor).expect("read").is_some(), "and every commit after the cursor is there");
}

/// How many times a part that reads while another commits reads before it is refused: far more than it takes.
const LOOKS: usize = 4096;

/// Sets the flag the reading part waits on as the part that commits ends, finished or panicked: a panic in it fails
/// the run, where the reading would otherwise go on for ever.
struct Over(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A process reads the commits after one it saw while another commits and checkpoints, which deletes segments,
/// the two interleaved at every call in an order a seed draws: a segment deleted under the reading is a trim, and
/// the reading is answered all the same, never refused.
#[test]
fn a_reading_of_the_journal_is_answered_while_another_process_trims_it() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    use hardwood_sim::machine::{Machine, Process};
    use hardwood_sim::schedule::{self, Deaths, Part};
    let (mut answers, mut most) = ((0, 0), 0);
    for seed in 0..16 {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let (seen, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        drop(maker);
        let read = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&read);
        let done = Arc::new(AtomicBool::new(false));
        let over = Arc::clone(&done);
        let looked = Arc::new(Mutex::new(0));
        let looked_by = Arc::clone(&looked);
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                // The other reads until this part is over, however it ends: a panic too.
                let _over = Over(done);
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                for n in 0..5u8 {
                    hold.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
                    hold.checkpoint().expect("it is taken");
                }
            }),
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let mut looks = 0;
                while !over.load(Ordering::SeqCst) {
                    looks += 1;
                    assert!(looks <= LOOKS, "a reading looked {LOOKS} times and the commits were not over");
                    let answer = hold.changes(seen).map(|changes| changes.map(|changes| changes.len()));
                    into.lock().expect("held").push(answer);
                }
                *looked_by.lock().expect("held") = looks;
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        most = most.max(*looked.lock().expect("held"));
        for answer in read.lock().expect("held").iter() {
            match answer {
                Ok(Some(_)) => answers.0 += 1,
                Ok(None) => answers.1 += 1,
                Err(refused) => panic!("seed {seed}: a reading refused while the journal was trimmed: {refused:?}"),
            }
        }
    }
    eprintln!("trimmed under: {} held, {} not; at most {most} looks", answers.0, answers.1);
    assert!(answers.0 > 0 && answers.1 > 0);
    // The bound is far from what the looks come to, so a change that makes them climb is seen before it is reached.
    assert!(most <= LOOKS / 4, "{most} looks, against a bound of {LOOKS}");
}
