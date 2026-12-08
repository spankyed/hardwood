//! Units held across calls, held to the reference (`unit.reads-hold`): what a unit becomes at its first write is the
//! kernel's [`Hold::begin_from`], here run on the simulated machine by processes that commit, checkpoint and let time
//! pass while units are open.
//!
//! Each unit reads its snapshot over several calls, with tracking on from its start, and each answer is the
//! reference's at the commit it holds. Other processes, and its own, commit between, some aimed at what it read; some
//! commits are large and checkpointed, so that the journal no longer holds every commit since a unit's snapshot and
//! the stamps answer instead. Then the unit writes:
//!
//! - where a commit since its snapshot changed the answer to any read it made, it is refused `Changed`, whichever of
//!   the journal and the stamps answered;
//! - where the journal holds every commit since and none of them touched a tree it read, nor the catalog where it
//!   listed the trees, it is begun: the journal's answer is exact, and no commit to another tree refuses it;
//! - begun, it holds the writer, its marks set before anything it writes, and commits as the number it was given,
//!   after every commit it was checked against;
//! - refused, the write is given up: another process takes the writer at once;
//! - a unit whose snapshot expired reads nothing more and is refused `Expired`; and with leases that never run out,
//!   none is.

use std::collections::BTreeSet;
use std::ops::Bound;

use hardwood_checks::Drawn;
use hardwood_checks::kernel::lift;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{self, Db};
use hardwood_reference::{Answer, At, Op, Reference, Refusal};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"units held, read";
const PAGE: u32 = 4096;
/// The trees units read and commits write, some of them not there at times.
const NAMES: [&[u8]; 4] = [b"t", b"u", b"v", b"w"];
/// The tree large commits write, which no unit reads but by listing the trees.
const FILLER: &[u8] = b"z";
const KEYS: u64 = 12;
/// The bytes of a value put to trim the journal.
const FILL: usize = 64 << 10;

/// An operation of the contract's, answered by the kernel's tree at its newest commit, or by the refusal the contract
/// has; or what else the tree refused, which a reader whose snapshot expired may be.
fn ask<F: File>(db: &mut Db<F>, op: &Op) -> Result<Answer, tree::Error> {
    let newest = tree::At::Newest;
    let answered = match op {
        Op::Get { tree, key, .. } => db.get(newest, tree, key).map(Answer::Value),
        Op::Scan { tree, range, backward, limit, .. } => {
            db.scan(newest, tree, range, *backward, *limit).map(Answer::Pairs)
        }
        Op::Count { tree, range, .. } => db.count(newest, tree, range).map(Answer::Number),
        Op::Rank { tree, key, .. } => db.rank(newest, tree, key).map(Answer::Number),
        Op::Select { tree, n, .. } => db.select(newest, tree, *n).map(Answer::Pair),
        Op::Trees { .. } => db.trees(newest).map(Answer::Names),
        Op::Put { tree, key, value } => db.put(tree, key, value).map(Answer::Was),
        Op::Delete { tree, key } => db.delete(tree, key).map(Answer::Was),
        Op::DeleteRange { tree, range } => db.delete_range(tree, range).map(Answer::Number),
        Op::Drop { tree } => db.drop_tree(tree).map(Answer::Was),
        Op::Rename { from, to } => db.rename(from, to).map(|()| Answer::Done),
        Op::Swap { one, other } => db.swap(one, other).map(|()| Answer::Done),
        other => panic!("{other:?} is not drawn"),
    };
    match answered {
        Err(tree::Error::NoSuchTree) => Ok(Answer::Refused(Refusal::NoSuchTree)),
        Err(tree::Error::TreeThere) => Ok(Answer::Refused(Refusal::TreeThere)),
        answered => answered,
    }
}

/// The same read asked of what `at` holds.
fn read_at(op: &Op, at: At) -> Op {
    match op.clone() {
        Op::Get { tree, key, .. } => Op::Get { at, tree, key },
        Op::Scan { tree, range, backward, limit, .. } => Op::Scan { at, tree, range, backward, limit },
        Op::Count { tree, range, .. } => Op::Count { at, tree, range },
        Op::Rank { tree, key, .. } => Op::Rank { at, tree, key },
        Op::Select { tree, n, .. } => Op::Select { at, tree, n },
        Op::Trees { .. } => Op::Trees { at },
        other => panic!("{other:?} is not a read"),
    }
}

/// What a write touched, as far as a unit's reads go: the trees whose keys it changed, and whether it changed which
/// trees there are or under what names.
#[derive(Default)]
struct Touched {
    trees: BTreeSet<Vec<u8>>,
    /// The trees whose keys it changed: put, or deleted and there.
    keys: BTreeSet<Vec<u8>>,
    catalog: bool,
}

impl Touched {
    /// Note what `op` did, answered `answer`.
    fn note(&mut self, op: &Op, answer: &Answer, there: &BTreeSet<Vec<u8>>) {
        if matches!(answer, Answer::Refused(_)) {
            return;
        }
        match op {
            Op::Put { tree, .. } | Op::Delete { tree, .. } | Op::DeleteRange { tree, .. } => {
                self.trees.insert(tree.clone());
                // A delete that found nothing changed no key, and is not kept.
                if matches!(op, Op::Put { .. }) || !matches!(answer, Answer::Was(false) | Answer::Number(0)) {
                    self.keys.insert(tree.clone());
                }
                self.catalog |= !there.contains(tree);
            }
            Op::Drop { tree } => {
                self.trees.insert(tree.clone());
                self.catalog = true;
            }
            Op::Rename { from: one, to: other } | Op::Swap { one, other } => {
                self.trees.extend([one.clone(), other.clone()]);
                self.catalog = true;
            }
            _ => {}
        }
    }
}

/// A unit held: the process it is of, its reader, the reference's hold of its snapshot, what it read and was
/// answered, and whether a read of it was refused as expired.
struct Unit {
    of: usize,
    reader: Reader<Process>,
    since: Seq,
    held: u64,
    reads: Vec<(Op, Answer)>,
    /// The trees whose making it asked (`Db::made`), a read of the name alone, and what it was answered.
    made: Vec<(Vec<u8>, Option<Seq>)>,
    expired: bool,
}

/// How many times each was seen, over every run.
#[derive(Default, Debug)]
struct Seen {
    /// Refused `Changed` with what it read changed, while the journal held every commit since, and once it did not.
    changed_by_journal: u64,
    changed_by_stamps: u64,
    /// Begun with commits since, while the journal held them all, and once it did not.
    begun_by_journal: u64,
    begun_by_stamps: u64,
    /// Begun where a commit since changed keys of a tree whose keys it read, its answers the same, while the journal
    /// held every commit since, and once it did not: the journal's ranges, finer than a tree, let the first through.
    begun_though_keys_by_journal: u64,
    begun_though_keys_by_stamps: u64,
    /// Begun where a commit since touched a tree it read otherwise: changed keys of one whose name alone it read, or
    /// renamed or swapped it.
    begun_though_named: u64,
    /// Refused `Changed` with nothing it read changed.
    refused_unchanged: u64,
    /// Refused `Expired`, and a read refused as expired before it.
    expired: u64,
    read_expired: u64,
    /// Refused by the stamps, a tree it read made or gone since and nothing else it read changed.
    made_or_gone: u64,
    /// Refused where when a tree was made is all that changed of what it read.
    made_changed: u64,
    /// Commits made to trim the journal.
    fillers: u64,
}

struct Run<'a> {
    seed: u64,
    seen: &'a mut Seen,
    drawn: Drawn,
    machine: Machine,
    holds: Vec<Hold<Process>>,
    reference: Reference,
    /// Every commit, its number and what it touched.
    commits: Vec<(Seq, Touched)>,
    units: Vec<Unit>,
    /// Whether leases run out, so that a unit's snapshot may expire.
    leases_run_out: bool,
}

impl Run<'_> {
    /// The trees there are, as the reference has them at its newest commit.
    fn there(&mut self) -> BTreeSet<Vec<u8>> {
        let Answer::Names(names) = self.reference.ask(&Op::Trees { at: At::Newest }) else { panic!("listed") };
        names.into_iter().collect()
    }

    fn key(&mut self) -> Vec<u8> {
        vec![self.drawn.below(KEYS) as u8]
    }

    fn range(&mut self) -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
        let (one, other) = (self.drawn.below(KEYS + 1) as u8, self.drawn.below(KEYS + 1) as u8);
        let (start, end) = (one.min(other), one.max(other));
        let start = if self.drawn.once_in(4) { Bound::Unbounded } else { Bound::Included(vec![start]) };
        let end = if self.drawn.once_in(4) { Bound::Unbounded } else { Bound::Excluded(vec![end]) };
        (start, end)
    }

    fn name(&mut self) -> Vec<u8> {
        NAMES[self.drawn.below(NAMES.len() as u64) as usize].to_vec()
    }

    /// A read drawn, of the newest commit.
    fn read(&mut self) -> Op {
        let (at, tree) = (At::Newest, self.name());
        match self.drawn.below(12) {
            0..=3 => Op::Get { at, key: self.key(), tree },
            4..=6 => {
                let limit = if self.drawn.once_in(2) { 1 + self.drawn.below(4) as usize } else { usize::MAX };
                Op::Scan { at, range: self.range(), backward: self.drawn.once_in(3), limit, tree }
            }
            7 | 8 => Op::Count { at, range: self.range(), tree },
            9 => Op::Rank { at, key: self.key(), tree },
            10 => Op::Select { at, n: self.drawn.below(KEYS), tree },
            _ => Op::Trees { at },
        }
    }

    /// A write drawn: aimed, where a unit is held, at a tree and key it read.
    fn write(&mut self) -> Op {
        let read: Vec<&Op> = self.units.iter().flat_map(|unit| unit.reads.iter().map(|(op, _)| op)).collect();
        let aimed = (!read.is_empty() && self.drawn.once_in(2))
            .then(|| read[self.drawn.below(read.len() as u64) as usize].clone());
        let (tree, key) = match aimed {
            Some(Op::Get { tree, key, .. } | Op::Rank { tree, key, .. }) => (tree, key),
            Some(Op::Scan { tree, .. } | Op::Count { tree, .. } | Op::Select { tree, .. }) => (tree, self.key()),
            _ => (self.name(), self.key()),
        };
        match self.drawn.below(20) {
            0..=11 => {
                // Most large enough, at most a quarter of a page and kept in the leaf, that a tree of five keys or more
                // spans leaves, and the stamps, asked of the pages under a range read, can tell a change to keys it
                // read from one to other keys of the tree.
                let len = if self.drawn.once_in(3) { 1 + self.drawn.below(20) } else { 900 + self.drawn.below(101) };
                let value = vec![self.drawn.below(4) as u8; len as usize];
                Op::Put { tree, key, value }
            }
            12..=15 => Op::Delete { tree, key },
            16 | 17 => Op::DeleteRange { range: self.range(), tree },
            18 => Op::Drop { tree },
            _ => {
                let other = NAMES
                    .iter()
                    .map(|name| name.to_vec())
                    .filter(|name| *name != tree)
                    .nth(self.drawn.below(3) as usize);
                let other = other.expect("another name");
                if self.drawn.once_in(2) { Op::Rename { from: tree, to: other } } else { Op::Swap { one: tree, other } }
            }
        }
    }

    /// Commit `ops` by process `of`, asked of the reference alike.
    fn commit(&mut self, of: usize, ops: &[Op], step: &str) {
        let seed = self.seed;
        let there = self.there();
        self.reference.ask(&Op::Begin);
        let mut touched = Touched::default();
        let mut expected = Vec::new();
        for op in ops {
            let answer = self.reference.ask(op);
            touched.note(op, &answer, &there);
            expected.push(answer);
        }
        self.reference.ask(&Op::Commit);
        let (seq, answers) = self.holds[of]
            .transact(|db| ops.iter().map(|op| ask(db, op)).collect::<Result<Vec<_>, _>>())
            .unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        assert_eq!(answers, expected, "seed {seed}, {step}: {ops:?}");
        if self.commits.last().is_none_or(|(newest, _)| *newest != seq) {
            self.commits.push((seq, touched));
        }
    }

    /// Commits of large values to the filler tree, each checkpointed, until the journal no longer holds every commit
    /// after the oldest unit's snapshot: what a unit's write is then checked by is the stamps.
    fn trim(&mut self, step: &str) {
        let seed = self.seed;
        let of = self.drawn.below(self.holds.len() as u64) as usize;
        let Some(since) = self.units.iter().map(|unit| unit.since).min() else { return };
        for n in 0..=u8::MAX {
            // Asked after doubling only: each asking reads the whole journal.
            if (n == 0 || n.is_power_of_two()) && self.holds[of].changes(since).expect("it is read").is_none() {
                return;
            }
            let (seq, ()) = self.holds[of]
                .transact(|db| db.put(FILLER, &[n], &vec![n; FILL]).map(|_| ()))
                .unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
            self.commits.push((
                seq,
                Touched {
                    trees: BTreeSet::from([FILLER.to_vec()]),
                    keys: BTreeSet::from([FILLER.to_vec()]),
                    catalog: false,
                },
            ));
            self.seen.fillers += 1;
            self.holds[of].checkpoint().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        }
        if self.holds[of].changes(since).expect("it is read").is_none() {
            return;
        }
        panic!("seed {seed}, {step}: the journal still holds every commit after {since:?}");
    }

    /// A unit begun with one read, one commit that makes the tree it read or takes it away or names it again, the
    /// journal trimmed past them, and the unit's write: the stamps asked of a tree there at one end and not at the
    /// other, with nothing else it read changed to answer for it.
    fn made_or_gone(&mut self, of: usize, step: &str) {
        self.begin(of, 0, step);
        let at = self.units.len() - 1;
        if self.drawn.once_in(2) {
            let name = self.name();
            self.read_made(at, name, step);
        } else {
            self.read_more(at, 1, step);
        }
        let made = self.units[at].made.first().map(|(name, _)| name.clone());
        let tree = match self.units[at].reads.first() {
            _ if made.is_some() => made.expect("a name"),
            Some((
                Op::Get { tree, .. }
                | Op::Scan { tree, .. }
                | Op::Count { tree, .. }
                | Op::Rank { tree, .. }
                | Op::Select { tree, .. },
                _,
            )) => tree.clone(),
            Some((Op::Trees { .. }, _)) => self.name(),
            _ => return,
        };
        let there = self.there();
        let renamed = self.drawn.once_in(2);
        let op = match NAMES.iter().map(|name| name.to_vec()).find(|name| !there.contains(name)) {
            _ if !there.contains(&tree) => Op::Put { key: self.key(), value: vec![1], tree },
            Some(to) if renamed => Op::Rename { from: tree, to },
            _ => Op::Drop { tree },
        };
        let by = self.drawn.below(self.holds.len() as u64) as usize;
        self.commit(by, &[op], step);
        self.trim(step);
        let refused = self.seen.changed_by_stamps;
        self.write_unit(at, step);
        self.seen.made_or_gone += self.seen.changed_by_stamps - refused;
    }

    /// Begin a unit on process `of` with `reads` reads: a reader, tracking from its start, and the reference's hold of
    /// the same commit.
    fn begin(&mut self, of: usize, reads: u64, step: &str) {
        let seed = self.seed;
        let mut reader = self.holds[of].read().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        reader
            .read(|tree| {
                tree.track();
                Ok(())
            })
            .unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        let Answer::Held(held) = self.reference.ask(&Op::Hold) else { panic!("held") };
        let since = reader.seq();
        assert_eq!(Some(since), self.commits.last().map(|(seq, _)| *seq), "seed {seed}, {step}: the newest commit");
        self.units.push(Unit { of, reader, since, held, reads: Vec::new(), made: Vec::new(), expired: false });
        self.read_more(self.units.len() - 1, reads, step);
    }

    /// `reads` reads more of unit `at`, each answered as the reference answers of its snapshot.
    fn read_more(&mut self, at: usize, reads: u64, step: &str) {
        for _ in 0..reads {
            if self.drawn.once_in(8) {
                let name = self.name();
                self.read_made(at, name, step);
                continue;
            }
            let op = self.read();
            self.read_one(at, op, step);
        }
    }

    /// Unit `at` reads `op`, answered as the reference answers of its snapshot.
    fn read_one(&mut self, at: usize, op: Op, step: &str) {
        let seed = self.seed;
        let unit = &mut self.units[at];
        let answered = unit.reader.read(|tree| ask(tree, &op));
        match answered {
            Ok(answer) => {
                assert!(!unit.expired, "seed {seed}, {step}: a unit whose snapshot expired read {op:?}");
                let expected = self.reference.ask(&read_at(&op, At::Held(unit.held)));
                assert_eq!(answer, expected, "seed {seed}, {step}: {op:?} of {:?}", unit.since);
                unit.reads.push((op, answer));
            }
            Err(Error::Expired) => {
                assert!(self.leases_run_out, "seed {seed}, {step}: a lease that never runs out expired");
                self.seen.read_expired += u64::from(!unit.expired);
                unit.expired = true;
            }
            Err(failed) => panic!("seed {seed}, {step}: {op:?}: {failed:?}"),
        }
    }

    /// A unit begun reading one key at the low end of a tree, a commit since of a key at the high end, the journal
    /// trimmed past them, and the unit's write: the stamps asked of the pages under the key it read, which are not
    /// those written where the tree spans leaves and the write split or joined none.
    fn far_leaf(&mut self, of: usize, step: &str) {
        self.begin(of, 0, step);
        let at = self.units.len() - 1;
        let tree = NAMES[self.drawn.below(3) as usize].to_vec();
        let read = Op::Get { at: At::Newest, key: vec![self.drawn.below(3) as u8], tree: tree.clone() };
        self.read_one(at, read, step);
        let value = vec![self.drawn.below(4) as u8; 900 + self.drawn.below(101) as usize];
        let op = Op::Put { key: vec![(KEYS - 1 - self.drawn.below(3)) as u8], value, tree };
        let by = self.drawn.below(self.holds.len() as u64) as usize;
        self.commit(by, &[op], step);
        self.trim(step);
        self.write_unit(at, step);
    }

    /// Unit `at` asks when `name` was made: a read of the name alone, whose answer the reference has no part in, and
    /// which is held to the newest commit's when the unit writes.
    fn read_made(&mut self, at: usize, name: Vec<u8>, step: &str) {
        let seed = self.seed;
        let unit = &mut self.units[at];
        match unit.reader.read(|tree| tree.made(tree::At::Newest, &name)) {
            Ok(made) => {
                assert!(!unit.expired, "seed {seed}, {step}: a unit whose snapshot expired read {name:?}'s making");
                assert!(made.is_none_or(|made| made <= unit.since), "seed {seed}, {step}: {name:?} made after");
                unit.made.push((name, made));
            }
            Err(Error::Expired) => {
                assert!(self.leases_run_out, "seed {seed}, {step}: a lease that never runs out expired");
                self.seen.read_expired += u64::from(!unit.expired);
                unit.expired = true;
            }
            Err(failed) => panic!("seed {seed}, {step}: {name:?}: {failed:?}"),
        }
    }

    /// When each of `names` was made, as process `of` reads its newest commit.
    fn made_now(&mut self, of: usize, names: &[(Vec<u8>, Option<Seq>)], step: &str) -> Vec<(Vec<u8>, Option<Seq>)> {
        let seed = self.seed;
        let mut reader = self.holds[of].read().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        names
            .iter()
            .map(|(name, _)| (name.clone(), reader.read(|tree| tree.made(tree::At::Newest, name)).expect("it is read")))
            .collect()
    }

    /// Unit `at` writes: begun from what it read, or refused and given up.
    fn write_unit(&mut self, at: usize, step: &str) {
        let seed = self.seed;
        let unit = self.units.swap_remove(at);
        let of = unit.of;
        // What the reference says: whether any answer it read is not what it would be now, and whether every commit
        // since, all held by the journal, touched nothing it read.
        let answered = unit.reads.iter().any(|(op, answer)| self.reference.ask(&read_at(op, At::Newest)) != *answer);
        let made = self.made_now(of, &unit.made, step) != unit.made;
        let changed = answered || made;
        let listed = unit.reads.iter().any(|(op, _)| matches!(op, Op::Trees { .. }));
        // The trees whose keys it read: a read refused, the tree not there, or of a range with no keys in it, reads its
        // name alone.
        let empty = |range: &(Bound<Vec<u8>>, Bound<Vec<u8>>)| matches!(range, (Bound::Included(start), Bound::Excluded(end)) if start >= end);
        let read_keys: BTreeSet<Vec<u8>> = unit
            .reads
            .iter()
            .filter(|(_, answer)| !matches!(answer, Answer::Refused(_)))
            .filter_map(|(op, _)| match op {
                Op::Scan { range, .. } | Op::Count { range, .. } if empty(range) => None,
                Op::Get { tree, .. }
                | Op::Scan { tree, .. }
                | Op::Count { tree, .. }
                | Op::Rank { tree, .. }
                | Op::Select { tree, .. } => Some(tree.clone()),
                _ => None,
            })
            .collect();
        let read: BTreeSet<Vec<u8>> = unit
            .reads
            .iter()
            .filter_map(|(op, _)| match op {
                Op::Get { tree, .. }
                | Op::Scan { tree, .. }
                | Op::Count { tree, .. }
                | Op::Rank { tree, .. }
                | Op::Select { tree, .. } => Some(tree.clone()),
                _ => None,
            })
            .chain(unit.made.iter().map(|(name, _)| name.clone()))
            .collect();
        let since: Vec<&Touched> =
            self.commits.iter().filter(|(seq, _)| *seq > unit.since).map(|(_, touched)| touched).collect();
        let touched = since.iter().any(|touched| touched.trees.intersection(&read).next().is_some())
            || (listed && since.iter().any(|touched| touched.catalog));
        let keys = since.iter().any(|touched| touched.keys.intersection(&read_keys).next().is_some());
        let journal = self.holds[of].changes(unit.since).expect("it is read").is_some();
        let newest = self.commits.last().map(|(seq, _)| *seq).expect("a commit was made");
        let expired = unit.expired;
        let marks = self.drawn.below(3) as usize;
        match self.holds[of].begin_from(unit.reader, marks) {
            Ok(seq) => {
                assert!(!expired, "seed {seed}, {step}: a unit whose snapshot expired was begun");
                assert!(!changed, "seed {seed}, {step}: a unit was begun though a commit since changed what it read");
                assert!(seq > newest, "seed {seed}, {step}: {seq:?} is not after {newest:?}");
                match (journal, keys, touched) {
                    (true, true, _) => self.seen.begun_though_keys_by_journal += 1,
                    (false, true, _) => self.seen.begun_though_keys_by_stamps += 1,
                    (_, false, true) => self.seen.begun_though_named += 1,
                    (true, false, false) => self.seen.begun_by_journal += u64::from(!since.is_empty()),
                    (false, false, false) => self.seen.begun_by_stamps += 1,
                }
                self.written(of, seq, newest, marks, step);
            }
            Err(Error::Changed) => {
                assert!(!expired, "seed {seed}, {step}: a unit whose snapshot expired was answered changed");
                assert!(
                    changed || !journal || touched,
                    "seed {seed}, {step}: refused though the journal held every commit since and none touched what it \
                     read"
                );
                self.seen.made_changed += u64::from(made && !answered);
                match (changed, journal) {
                    (false, _) => self.seen.refused_unchanged += 1,
                    (true, true) => self.seen.changed_by_journal += 1,
                    (true, false) => self.seen.changed_by_stamps += 1,
                }
                self.given_up(of, step);
            }
            Err(Error::Expired) => {
                assert!(self.leases_run_out, "seed {seed}, {step}: a lease that never runs out expired");
                self.seen.expired += 1;
                self.given_up(of, step);
            }
            Err(failed) => panic!("seed {seed}, {step}: {failed:?}"),
        }
        self.reference.ask(&Op::LetGo(unit.held));
    }

    /// A unit begun as `seq` on process `of` with `marks` marks, after `newest`: what it writes, a mark perhaps rolled
    /// back to, its commit, and every row then as the reference has it. One that did nothing, or rolled back all it
    /// did, commits nothing, and answers the newest commit.
    fn written(&mut self, of: usize, seq: Seq, newest: Seq, marks: usize, step: &str) {
        let seed = self.seed;
        assert!(self.holds[of].writing(), "seed {seed}, {step}: begun, it holds the writer");
        let there = self.there();
        self.reference.ask(&Op::Begin);
        for _ in 0..marks {
            self.reference.ask(&Op::Savepoint);
        }
        let ops: Vec<Op> = (0..self.drawn.below(4)).map(|_| self.write()).collect();
        let mut touched = Touched::default();
        for op in &ops {
            let expected = self.reference.ask(op);
            touched.note(op, &expected, &there);
            assert_eq!(ask(self.holds[of].tree(), op), Ok(expected), "seed {seed}, {step}: {op:?}");
        }
        // A mark set before the unit wrote is at its first write: rolled back to, nothing it wrote is left.
        if marks > 0 && self.drawn.once_in(2) {
            let mark = 1 + self.drawn.below(marks as u64) as usize;
            assert_eq!(self.reference.ask(&Op::Rollback(mark)), Answer::Done);
            assert_eq!(self.holds[of].tree().rollback(mark), Ok(()), "seed {seed}, {step}: mark {mark} of {marks}");
            touched = Touched::default();
        }
        assert_eq!(self.holds[of].tree().rollback(marks + 1), Err(tree::Error::NoSuchMark), "seed {seed}, {step}");
        self.reference.ask(&Op::Commit);
        let did = !self.holds[of].tree().done().expect("a write is open").is_empty();
        let expected = if did { seq } else { newest };
        assert_eq!(self.holds[of].commit(), Ok(expected), "seed {seed}, {step}: it commits as the number it was given");
        if did {
            self.commits.push((seq, touched));
        }
        self.rows_agree(of, step);
    }

    /// Every row of every tree units read, as process `of` reads its newest commit, is the reference's.
    fn rows_agree(&mut self, of: usize, step: &str) {
        let seed = self.seed;
        let mut reader = self.holds[of].read().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        for name in NAMES {
            let all = (Bound::Unbounded, Bound::Unbounded);
            let scan = Op::Scan { at: At::Newest, tree: name.to_vec(), range: all, backward: false, limit: usize::MAX };
            let rows = reader.read(|tree| ask(tree, &scan)).expect("it is read");
            assert_eq!(rows, self.reference.ask(&scan), "seed {seed}, {step}: {name:?}");
        }
    }

    /// The write refused is given up: another process takes the writer and lets it go.
    fn given_up(&mut self, of: usize, step: &str) {
        let seed = self.seed;
        assert!(!self.holds[of].writing(), "seed {seed}, {step}: a refused unit holds no write");
        let other = (of + 1) % self.holds.len();
        self.holds[other].begin().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        self.holds[other].give_up().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
    }
}

fn run(seed: u64, steps: usize, seen: &mut Seen) {
    let machine = Machine::new();
    let mut drawn = Drawn::new(seed);
    let leases_run_out = drawn.once_in(3);
    let mut holds = vec![Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made")];
    for _ in 0..2 {
        holds.push(Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins"));
    }
    for hold in &mut holds {
        hold.set_lease(if leases_run_out { 1 } else { u64::MAX / 4 });
    }
    let mut run = Run {
        seed,
        seen,
        drawn,
        machine,
        holds,
        reference: Reference::new(lift),
        commits: Vec::new(),
        units: Vec::new(),
        leases_run_out,
    };
    // Trees of two leaves or more from the start, values of a quarter of a page each: what the stamps are asked of a
    // tree is the pages under each range read, and a tree of one leaf answers every range alike.
    let start: Vec<Op> = NAMES[..3]
        .iter()
        .flat_map(|tree| {
            (0..KEYS as u8).step_by(2).map(|key| Op::Put {
                tree: tree.to_vec(),
                key: vec![key],
                value: vec![key; 1000],
            })
        })
        .chain((0..KEYS as u8).step_by(2).map(|key| Op::Put {
            tree: FILLER.to_vec(),
            key: vec![key],
            value: vec![key],
        }))
        .collect();
    run.commit(0, &start, "the start");
    for step in 0..steps {
        let step = &format!("step {step}");
        let of = run.drawn.below(run.holds.len() as u64) as usize;
        match run.drawn.below(12) {
            0 | 1 if run.units.len() < 4 => {
                let reads = 1 + run.drawn.below(3);
                run.begin(of, reads, step);
            }
            2 if !run.units.is_empty() => {
                let at = run.drawn.below(run.units.len() as u64) as usize;
                let reads = 1 + run.drawn.below(3);
                run.read_more(at, reads, step);
            }
            3 | 4 if !run.units.is_empty() => {
                let at = run.drawn.below(run.units.len() as u64) as usize;
                run.write_unit(at, step);
            }
            5 if !run.units.is_empty() => {
                // A unit let go without writing: its reader ends, and nothing is committed.
                let at = run.drawn.below(run.units.len() as u64) as usize;
                let unit = run.units.swap_remove(at);
                run.reference.ask(&Op::LetGo(unit.held));
            }
            6 => run.trim(step),
            // Alone, so that the journal is trimmed past its own snapshot.
            9 if run.units.is_empty() => run.made_or_gone(of, step),
            10 if run.units.is_empty() => run.far_leaf(of, step),
            7 => {
                run.machine.advance(60_000);
                let ops = vec![run.write()];
                run.commit(of, &ops, step);
            }
            _ => {
                let ops: Vec<Op> = (0..=run.drawn.below(3)).map(|_| run.write()).collect();
                run.commit(of, &ops, step);
            }
        }
    }
    while !run.units.is_empty() {
        run.write_unit(0, "the end");
    }
}

/// Units held across calls on processes that commit, checkpoint and let time pass: each becomes a write only if
/// nothing it read changed, by the journal and by the stamps, is refused once its snapshot expired, and gives the
/// write up when refused.
// holds: unit.reads-hold
#[test]
fn a_unit_held_across_calls_becomes_a_write_only_if_nothing_it_read_changed() {
    let mut seen = Seen::default();
    for seed in 0..300 {
        run(seed, 60, &mut seen);
    }
    println!("{seen:?}");
    assert!(
        seen.changed_by_journal > 100
            && seen.changed_by_stamps > 20
            && seen.begun_by_journal > 50
            && seen.begun_by_stamps > 20
            && seen.begun_though_keys_by_journal > 20
            && seen.begun_though_keys_by_stamps > 100
            && seen.expired > 20
            && seen.read_expired > 10
            && seen.made_or_gone > 50
            && seen.made_changed > 20,
        "{seen:?}"
    );
}

/// A unit that read only a tree's name, asking when it was made, and that tree made, taken away or named again since,
/// with the journal trimmed past it: the stamps answer it changed, by the name's entry in the catalog.
#[test]
fn a_unit_that_read_only_a_name_is_refused_once_its_tree_came_or_went_with_the_journal_trimmed() {
    let changes: [(&[u8], Op); 3] = [
        (b"w", Op::Put { tree: b"w".to_vec(), key: vec![1], value: vec![1] }),
        (b"t", Op::Drop { tree: b"t".to_vec() }),
        (b"t", Op::Rename { from: b"t".to_vec(), to: b"w".to_vec() }),
    ];
    for (tree, change) in changes {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        writer.transact(|db| db.put(b"t", &[1], &[1]).map(|_| ())).expect("it is committed");
        let mut reading = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let mut reader = reading.read().expect("it reads");
        let since = reader.seq();
        let before = reader
            .read(|db| {
                db.track();
                db.made(tree::At::Newest, tree)
            })
            .expect("it is read");
        writer.transact(|db| ask(db, &change).map(drop)).expect("it is committed");
        for n in 0..=u8::MAX {
            if writer.changes(since).expect("it is read").is_none() {
                break;
            }
            writer.transact(|db| db.put(FILLER, &[n], &vec![n; FILL]).map(|_| ())).expect("it is committed");
            writer.checkpoint().expect("it is taken");
        }
        let after = writer.read().expect("it reads").read(|db| db.made(tree::At::Newest, tree)).expect("it is read");
        assert_ne!(before, after, "{change:?} changed what it read");
        assert_eq!(reading.begin_from(reader, 0), Err(Error::Changed), "{change:?}");
    }
}

/// A unit that read one key of a tree of several leaves, and a commit since that changed another key, in another
/// leaf, with the journal trimmed past it: the stamps, asked of the pages under what it read, let it through; and
/// one that changed the key it read is refused.
#[test]
fn a_unit_whose_tree_changed_only_in_a_leaf_it_did_not_read_is_begun_with_the_journal_trimmed() {
    for (key, begun) in [(11, true), (0, false)] {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        writer
            .transact(|db| (0..KEYS as u8).try_for_each(|key| db.put(b"t", &[key], &[key; 1000]).map(drop)))
            .expect("it is committed");
        let mut reading = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let mut reader = reading.read().expect("it reads");
        let since = reader.seq();
        reader
            .read(|db| {
                db.track();
                db.get(tree::At::Newest, b"t", &[0])
            })
            .expect("it is read");
        writer.transact(|db| db.put(b"t", &[key], &[1; 1000]).map(drop)).expect("it is committed");
        for n in 0..=u8::MAX {
            if writer.changes(since).expect("it is read").is_none() {
                break;
            }
            writer.transact(|db| db.put(FILLER, &[n], &vec![n; FILL]).map(drop)).expect("it is committed");
            writer.checkpoint().expect("it is taken");
        }
        assert!(writer.changes(since).expect("it is read").is_none(), "the journal is trimmed");
        let expected = if begun { Ok(()) } else { Err(Error::Changed) };
        assert_eq!(reading.begin_from(reader, 0).map(drop), expected, "key {key} changed");
    }
}

/// A unit that read the first key of a tree of several leaves, that key taken away since with others after it, and
/// the journal trimmed past it, is refused: however many keys from the first go, the first leaf whole and nothing of
/// the next among them included.
#[test]
fn a_unit_whose_first_leaf_was_cut_whole_is_refused_with_the_journal_trimmed() {
    for gone in 1..=6 {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        writer
            .transact(|db| (0..KEYS as u8).try_for_each(|key| db.put(b"t", &[key], &[key; 1000]).map(drop)))
            .expect("it is committed");
        let mut reading = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let mut reader = reading.read().expect("it reads");
        let since = reader.seq();
        reader
            .read(|db| {
                db.track();
                db.get(tree::At::Newest, b"t", &[0])
            })
            .expect("it is read");
        // From no key at all: the first leaf of a tree covers every key before its own, the empty one included.
        let range = (Bound::Unbounded, Bound::Excluded(vec![gone]));
        writer.transact(|db| db.delete_range(b"t", &range).map(drop)).expect("it is committed");
        for n in 0..=u8::MAX {
            if writer.changes(since).expect("it is read").is_none() {
                break;
            }
            writer.transact(|db| db.put(FILLER, &[n], &vec![n; FILL]).map(drop)).expect("it is committed");
            writer.checkpoint().expect("it is taken");
        }
        assert!(writer.changes(since).expect("it is read").is_none(), "the journal is trimmed");
        assert_eq!(reading.begin_from(reader, 0).map(drop), Err(Error::Changed), "{gone} keys gone");
    }
}
