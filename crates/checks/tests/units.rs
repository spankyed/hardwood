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
    /// Begun where a commit since touched a tree it read, its answers the same.
    begun_though_touched: u64,
    /// Refused `Changed` with nothing it read changed.
    refused_unchanged: u64,
    /// Refused `Expired`, and a read refused as expired before it.
    expired: u64,
    read_expired: u64,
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
                let value = vec![self.drawn.below(4) as u8; 1 + self.drawn.below(20) as usize];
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
                .transact(|db| db.put(FILLER, &[n], &vec![n; 64 << 10]).map(|_| ()))
                .unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
            self.commits.push((seq, Touched { trees: BTreeSet::from([FILLER.to_vec()]), catalog: false }));
            self.holds[of].checkpoint().unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
        }
        panic!("seed {seed}, {step}: the journal still holds every commit after {since:?}");
    }

    /// Begin a unit on process `of`: a reader, tracking from its start, and the reference's hold of the same commit.
    fn begin(&mut self, of: usize, step: &str) {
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
        self.units.push(Unit { of, reader, since, held, reads: Vec::new(), expired: false });
        self.read_more(self.units.len() - 1, step);
    }

    /// A few reads more of unit `at`, each answered as the reference answers of its snapshot.
    fn read_more(&mut self, at: usize, step: &str) {
        let seed = self.seed;
        for _ in 0..=self.drawn.below(3) {
            let op = self.read();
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
    }

    /// Unit `at` writes: begun from what it read, or refused and given up.
    fn write_unit(&mut self, at: usize, step: &str) {
        let seed = self.seed;
        let unit = self.units.swap_remove(at);
        let of = unit.of;
        // What the reference says: whether any answer it read is not what it would be now, and whether every commit
        // since, all held by the journal, touched nothing it read.
        let changed = unit.reads.iter().any(|(op, answer)| self.reference.ask(&read_at(op, At::Newest)) != *answer);
        let listed = unit.reads.iter().any(|(op, _)| matches!(op, Op::Trees { .. }));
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
            .collect();
        let since: Vec<&Touched> =
            self.commits.iter().filter(|(seq, _)| *seq > unit.since).map(|(_, touched)| touched).collect();
        let touched = since.iter().any(|touched| touched.trees.intersection(&read).next().is_some())
            || (listed && since.iter().any(|touched| touched.catalog));
        let journal = self.holds[of].changes(unit.since).expect("it is read").is_some();
        let newest = self.commits.last().map(|(seq, _)| *seq).expect("a commit was made");
        let expired = unit.expired;
        let marks = self.drawn.below(3) as usize;
        match self.holds[of].begin_from(unit.reader, marks) {
            Ok(seq) => {
                assert!(!expired, "seed {seed}, {step}: a unit whose snapshot expired was begun");
                assert!(!changed, "seed {seed}, {step}: a unit was begun though a commit since changed what it read");
                assert!(seq > newest, "seed {seed}, {step}: {seq:?} is not after {newest:?}");
                match (journal, touched) {
                    (_, true) => self.seen.begun_though_touched += 1,
                    (true, false) => self.seen.begun_by_journal += u64::from(!since.is_empty()),
                    (false, false) => self.seen.begun_by_stamps += 1,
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
    let start: Vec<Op> = NAMES[..3]
        .iter()
        .chain([&FILLER])
        .flat_map(|tree| {
            (0..KEYS as u8).step_by(2).map(|key| Op::Put { tree: tree.to_vec(), key: vec![key], value: vec![key] })
        })
        .collect();
    run.commit(0, &start, "the start");
    for step in 0..steps {
        let step = &format!("step {step}");
        let of = run.drawn.below(run.holds.len() as u64) as usize;
        match run.drawn.below(12) {
            0 | 1 if run.units.len() < 4 => run.begin(of, step),
            2 if !run.units.is_empty() => {
                let at = run.drawn.below(run.units.len() as u64) as usize;
                run.read_more(at, step);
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
            && seen.begun_though_touched > 20
            && seen.expired > 20
            && seen.read_expired > 10,
        "{seen:?}"
    );
}
