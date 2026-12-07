//! Reads that know what they read, held to the reference: the kernel says what a read touched (`Db::track`), what
//! a commit changed (`tracked::dirty`), and whether a range may have changed since a commit (`Db::changed_since`);
//! the reference says, by a plain pass over its maps, whether the read's answer or the range's rows did change.
//!
//! Operations of every kind are drawn and asked of both. A set of reads is watched: each is asked of the kernel
//! with tracking on the newest commit, and at every commit after it is asked of the reference again. Where the
//! reference's answer is not what it was, the ranges the kernel recorded for the read must meet the ranges the
//! kernel says the commit changed (`tracked.misses-nothing`). And the newest commit's rows are kept for a while:
//! where the kernel says a range has not changed since one of them, the reference's rows of that range then and now
//! must be the same, across leaf removal, range delete, drop, rename and root swap (`stamp.covers-change`).
//!
//! What the kernel answers to each operation is the reference's answer too, as `kernel.rs` holds; here it is
//! asserted again only of the reads watched, since their ranges are the kernel's account of those very answers.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_checks::kernel::{KINDS, Kernel, lift};
use hardwood_checks::{Drawing, Drawn, Subject, draw};
use hardwood_format::seq::Seq;
use hardwood_kernel::tracked::{self, Ranges};
use hardwood_kernel::tree;
use hardwood_reference::{Answer, At, Op, Range, Reference};
use hardwood_sim::Call;

/// The read `op` asks, asked of the newest commit; nothing for an operation that is not a read.
fn of_the_newest(op: &Op) -> Option<Op> {
    let at = At::Newest;
    Some(match op.clone() {
        Op::Trees { .. } => Op::Trees { at },
        Op::Get { tree, key, .. } => Op::Get { at, tree, key },
        Op::Scan { tree, range, backward, limit, .. } => Op::Scan { at, tree, range, backward, limit },
        Op::Count { tree, range, .. } => Op::Count { at, tree, range },
        Op::Rank { tree, key, .. } => Op::Rank { at, tree, key },
        Op::Select { tree, n, .. } => Op::Select { at, tree, n },
        Op::Sum { tree, range, .. } => Op::Sum { at, tree, range },
        Op::LeastAndGreatest { tree, range, .. } => Op::LeastAndGreatest { at, tree, range },
        Op::ContentHash { tree, .. } => Op::ContentHash { at, tree },
        _ => return None,
    })
}

/// The tree and the range of keys a read asks of, if it asks of one: what a range of a stamp is asked of.
fn range_of(op: &Op) -> Option<(Vec<u8>, Range)> {
    let all = (Bound::Unbounded, Bound::Unbounded);
    match op {
        Op::Get { tree, key, .. } => Some((tree.clone(), (Bound::Included(key.clone()), Bound::Included(key.clone())))),
        Op::Scan { tree, range, .. }
        | Op::Count { tree, range, .. }
        | Op::Sum { tree, range, .. }
        | Op::LeastAndGreatest { tree, range, .. } => Some((tree.clone(), range.clone())),
        Op::Rank { tree, key, .. } => Some((tree.clone(), (Bound::Unbounded, Bound::Excluded(key.clone())))),
        Op::Select { tree, .. } | Op::ContentHash { tree, .. } => Some((tree.clone(), all)),
        _ => None,
    }
}

/// A read watched: what it is, what the reference answered when it was last asked, and what the kernel recorded
/// of it then.
struct Watch {
    op: Op,
    answer: Answer,
    ranges: Ranges,
}

/// Ask the kernel `op` with tracking on, and say what it answered and what it recorded.
fn tracked_read(kernel: &mut Kernel, op: &Op) -> (Answer, Ranges) {
    kernel.db_mut().track();
    let answer = kernel.ask(op).unwrap_or_else(|failed| panic!("{op:?}: {failed}"));
    let ranges = kernel.db_mut().tracked().expect("it was tracking");
    (answer, ranges)
}

/// Every tree's rows, as the reference has them at its newest commit.
type Rows = BTreeMap<Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>>;

fn rows(reference: &mut Reference) -> Rows {
    let Answer::Names(names) = reference.ask(&Op::Trees { at: At::Newest }) else { panic!("the trees are listed") };
    names
        .into_iter()
        .map(|tree| {
            let all = (Bound::Unbounded, Bound::Unbounded);
            let scan = Op::Scan { at: At::Newest, tree: tree.clone(), range: all, backward: false, limit: usize::MAX };
            let Answer::Pairs(pairs) = reference.ask(&scan) else { panic!("{tree:?} is read") };
            (tree, pairs)
        })
        .collect()
}

fn within(key: &[u8], (start, end): &Range) -> bool {
    let after = match start {
        Bound::Included(start) => key >= start.as_slice(),
        Bound::Excluded(start) => key > start.as_slice(),
        Bound::Unbounded => true,
    };
    let before = match end {
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
        Bound::Unbounded => true,
    };
    after && before
}

/// The rows of `tree` in `range`, or nothing if there is no such tree.
fn rows_in(rows: &Rows, tree: &[u8], range: &Range) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
    rows.get(tree).map(|pairs| pairs.iter().filter(|(key, _)| within(key, range)).cloned().collect())
}

/// How many times each was seen, over every run: that a check had something to hold.
#[derive(Default, Debug)]
struct Seen {
    /// A watched read whose answer a commit changed.
    changed: u64,
    /// A watched read whose ranges a commit met, its answer the same: what a read again costs and nothing else.
    met_unchanged: u64,
    /// A range the kernel said had not changed since a commit kept.
    unchanged: u64,
    /// Of those, ones where the database had changed between that commit and now.
    unchanged_among_changes: u64,
    /// A range the kernel said may have changed.
    may_have: u64,
    /// A commit refused partway through a write, with the write going on and committed after.
    refused_then_written_on: u64,
}

const WATCHED: usize = 24;
const KEPT: usize = 12;

/// One run: the kernel and the reference asked alike, the reads watched, and the commits whose rows are kept.
struct Run<'a> {
    seed: u64,
    seen: &'a mut Seen,
    pool: Vec<Op>,
    drawn: Drawn,
    kernel: Kernel,
    reference: Reference,
    watches: Vec<Watch>,
    kept: Vec<(Seq, Rows)>,
}

impl Run<'_> {
    /// Ask both, and say what the kernel's write had done if `op` committed it.
    fn ask(&mut self, op: &Op, step: &str) -> (Answer, Option<Vec<tree::Done>>) {
        let done = match op {
            Op::Commit => self.kernel.db().done().map(<[tree::Done]>::to_vec).ok(),
            _ => None,
        };
        let seed = self.seed;
        let answer = self.kernel.ask(op).unwrap_or_else(|failed| panic!("seed {seed}, {step}, {op:?}: {failed}"));
        assert_eq!(answer, self.reference.ask(op), "seed {seed}, {step}, {op:?}");
        match answer {
            Answer::Committed(_) => (answer, done),
            _ => (answer, None),
        }
    }

    /// After a commit that did `done`: every watched read held to it, the watches read again, and the stamps held
    /// to every commit kept, at ranges drawn and at the ranges in `aimed`.
    fn committed(&mut self, done: &[tree::Done], aimed: &[(Vec<u8>, Range)], step: &str) {
        let seed = self.seed;
        let dirty = tracked::dirty(done);
        // tracked.misses-nothing: every watched read whose answer the commit changed recorded a range it changed.
        for watch in &self.watches {
            let now = self.reference.ask(&watch.op);
            if now != watch.answer {
                self.seen.changed += 1;
                assert!(
                    watch.ranges.meets(&dirty),
                    "seed {seed}, {step}: {:?} answered {:?} and now {now:?}, and recorded {:?}, which meets none of \
                     what the commit changed, {dirty:?} (it did {done:?})",
                    watch.op,
                    watch.answer,
                    watch.ranges
                );
            } else if watch.ranges.meets(&dirty) {
                self.seen.met_unchanged += 1;
            }
        }
        // Some watches are let go and others taken up, and each is read again on the newest commit.
        if !self.pool.is_empty() {
            for _ in 0..4 {
                let op = self.pool[self.drawn.below(self.pool.len() as u64) as usize].clone();
                let watch = Watch { op, answer: Answer::Done, ranges: Ranges::new() };
                if self.watches.len() < WATCHED {
                    self.watches.push(watch);
                } else {
                    let at = self.drawn.below(self.watches.len() as u64) as usize;
                    self.watches[at] = watch;
                }
            }
        }
        for watch in &mut self.watches {
            let (answer, ranges) = tracked_read(&mut self.kernel, &watch.op);
            assert_eq!(answer, self.reference.ask(&watch.op), "seed {seed}, {step}, {:?}", watch.op);
            (watch.answer, watch.ranges) = (answer, ranges);
        }

        // stamp.covers-change: where the kernel says a range has not changed since a commit kept, it has not.
        let now = rows(&mut self.reference);
        let seq = self.kernel.db().seq(tree::At::Newest).expect("the newest commit has a number");
        let asked: Vec<(Vec<u8>, Range)> = aimed.to_vec();
        for at in 0..self.kept.len() {
            let mut ranges = asked.clone();
            for _ in 0..6 {
                let drawn = match self.drawn.below(4) {
                    0 => {
                        let (_, then) = &self.kept[at];
                        let nth = self.drawn.below(8) as usize;
                        now.keys()
                            .chain(then.keys())
                            .nth(nth)
                            .map(|tree| (tree.clone(), (Bound::Unbounded, Bound::Unbounded)))
                    }
                    _ if !self.pool.is_empty() => {
                        range_of(&self.pool[self.drawn.below(self.pool.len() as u64) as usize])
                    }
                    _ => None,
                };
                ranges.extend(drawn);
            }
            let (since, then) = &self.kept[at];
            for (tree, range) in ranges {
                let changed = self
                    .kernel
                    .db_mut()
                    .changed_since(tree::At::Newest, &tree, &range, *since)
                    .unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
                if changed {
                    self.seen.may_have += 1;
                    continue;
                }
                self.seen.unchanged += 1;
                self.seen.unchanged_among_changes += u64::from(then != &now);
                assert_eq!(
                    rows_in(then, &tree, &range),
                    rows_in(&now, &tree, &range),
                    "seed {seed}, {step}: {tree:?} {range:?} is said not to have changed since {since:?}, the \
                     newest being {seq:?}"
                );
            }
        }
        self.kept.push((seq, now));
        if self.kept.len() > KEPT {
            let at = self.drawn.below(KEPT as u64) as usize;
            self.kept.remove(at);
        }
    }

    /// The open write's commit refused at its first write to the file, which is after it has joined what it left
    /// small, and the write left open to go on: the tree's contract has the write as it was, to be committed again
    /// or given up, though the door gives it up. A write with nothing to write is committed, as both are told.
    fn refused_commit(&mut self, step: &str) {
        let seed = self.seed;
        let done = self.kernel.db().done().map(<[tree::Done]>::to_vec);
        let db = self.kernel.db_mut();
        db.store_mut().file_mut().refuse_next(Call::Write);
        let made = db.commit();
        db.store_mut().file_mut().refuse_no_more();
        match made {
            Err(_) => self.seen.refused_then_written_on += 1,
            Ok(_) => {
                assert!(
                    matches!(self.reference.ask(&Op::Commit), Answer::Committed(_)),
                    "seed {seed}, {step}: the reference commits"
                );
                let done = done.unwrap_or_else(|failed| panic!("seed {seed}, {step}: {failed:?}"));
                self.committed(&done, &[], step);
                self.ask(&Op::Begin, step);
            }
        }
    }

    /// A commit aimed at what one watched read answered: its last and first keys put again or taken away, the
    /// key it found, the ends of its range, or its tree swapped, named again, dropped or made. Say what it did, and
    /// the keys it changed.
    fn aim(&mut self, step: &str) {
        if self.watches.is_empty() {
            return;
        }
        let watch = &self.watches[self.drawn.below(self.watches.len() as u64) as usize];
        let (op, answer) = (watch.op.clone(), watch.answer.clone());
        let Some((tree, range)) = range_of(&op).or_else(|| match &op {
            Op::Trees { .. } => self.pool.iter().find_map(range_of),
            _ => None,
        }) else {
            return;
        };
        let rows = rows(&mut self.reference);
        let value =
            rows.get(&tree).and_then(|pairs| pairs.first()).map_or_else(|| vec![7; 24], |(_, value)| value.clone());
        let mut keys: Vec<Vec<u8>> = Vec::new();
        match &answer {
            Answer::Pairs(pairs) => {
                keys.extend(pairs.first().into_iter().chain(pairs.last()).map(|(key, _)| key.clone()))
            }
            Answer::Pair(Some((key, _))) => keys.push(key.clone()),
            _ => {}
        }
        if let Op::Get { key, .. } | Op::Rank { key, .. } = &op {
            keys.push(key.clone());
        }
        for bound in [&range.0, &range.1] {
            if let Bound::Included(key) | Bound::Excluded(key) = bound {
                keys.push(key.clone());
                let mut after = key.clone();
                after.push(0);
                keys.push(after);
            }
        }
        let mut ops = vec![Op::Begin];
        let mut aimed = Vec::new();
        // Where in the write a commit is refused, if one is: what it joined stays in memory, and the write goes on.
        let mut refused_at = None;
        match self.drawn.below(8) {
            // Keys before the range taken away, so that what holds them is left small and joined to what is beside
            // it, the commit refused once it has joined, and then the range cut out: asked after of the range.
            7 => {
                let before: Vec<Vec<u8>> = rows
                    .get(&tree)
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.clone())
                    .filter(|key| match &range.0 {
                        Bound::Included(start) | Bound::Excluded(start) => key < start,
                        Bound::Unbounded => false,
                    })
                    .collect();
                if let (Some(first), Bound::Included(start) | Bound::Excluded(start)) = (
                    before.len().checked_sub(1 + self.drawn.below(300) as usize).and_then(|at| before.get(at)),
                    &range.0,
                ) {
                    ops.push(Op::DeleteRange {
                        tree: tree.clone(),
                        range: (Bound::Included(first.clone()), Bound::Excluded(start.clone())),
                    });
                }
                refused_at = Some(ops.len());
                aimed.push((tree.clone(), range.clone()));
                ops.push(Op::DeleteRange { tree: tree.clone(), range: range.clone() });
            }
            // Every key of its range taken away, whole leaves with them where the range is wide: asked after of
            // the range, and of a few keys inside it, whose leaves may be gone and their neighbours' intervals moved.
            2 => {
                let inside: Vec<Vec<u8>> = rows
                    .get(&tree)
                    .into_iter()
                    .flatten()
                    .map(|(key, _)| key.clone())
                    .filter(|key| within(key, &range))
                    .collect();
                aimed.push((tree.clone(), range.clone()));
                for _ in 0..3 {
                    if let Some(key) = inside.get(self.drawn.below(inside.len().max(1) as u64) as usize) {
                        aimed.push((tree.clone(), (Bound::Included(key.clone()), Bound::Included(key.clone()))));
                    }
                }
                ops.push(Op::DeleteRange { tree: tree.clone(), range: range.clone() });
            }
            0 => {
                let other = rows.keys().filter(|name| **name != tree).nth(self.drawn.below(4) as usize).cloned();
                let other = other.unwrap_or_else(|| b"swapped in".to_vec());
                if !rows.contains_key(&other) {
                    ops.push(Op::Put { tree: other.clone(), key: b"k".to_vec(), value: value.clone() });
                }
                ops.push(if self.drawn.once_in(2) {
                    Op::Swap { one: tree.clone(), other }
                } else {
                    Op::Swap { one: other, other: tree.clone() }
                });
            }
            1 => ops.push(match (rows.contains_key(&tree), self.drawn.below(3)) {
                (true, 0) => Op::Drop { tree: tree.clone() },
                (true, _) => Op::Rename { from: tree.clone(), to: [tree.as_slice(), b" again"].concat() },
                (false, _) => Op::Put { tree: tree.clone(), key: b"made".to_vec(), value: value.clone() },
            }),
            _ => {
                for _ in 0..=self.drawn.below(3) {
                    if keys.is_empty() {
                        break;
                    }
                    let key = keys[self.drawn.below(keys.len() as u64) as usize].clone();
                    let (at, before) = (Bound::Included(key.clone()), Bound::Excluded(key.clone()));
                    aimed.push((tree.clone(), (Bound::Unbounded, at.clone())));
                    aimed.push((tree.clone(), (at.clone(), Bound::Unbounded)));
                    aimed.push((tree.clone(), (at.clone(), at)));
                    aimed.push((tree.clone(), (Bound::Unbounded, before.clone())));
                    aimed.push((tree.clone(), (before, Bound::Unbounded)));
                    ops.push(if self.drawn.once_in(2) {
                        Op::Delete { tree: tree.clone(), key }
                    } else {
                        let mut value = value.clone();
                        value.push(self.drawn.below(256) as u8);
                        Op::Put { tree: tree.clone(), key, value }
                    });
                }
            }
        }
        ops.push(Op::Commit);
        if refused_at.is_none() && ops.len() > 2 && self.drawn.once_in(4) {
            refused_at = Some(1 + self.drawn.below(ops.len() as u64 - 1) as usize);
        }
        let mut done = None;
        for (nth, op) in ops.iter().enumerate() {
            if refused_at == Some(nth) {
                self.refused_commit(step);
            }
            let (_, did) = self.ask(op, step);
            done = done.or(did);
        }
        if let Some(done) = done {
            self.committed(&done, &aimed, &format!("{step}, aimed at {op:?}"));
        }
    }
}

fn run(seed: u64, steps: usize, drawing: &Drawing, seen: &mut Seen) {
    let ops = draw(seed, steps, drawing, lift);
    let pool: Vec<Op> = ops.iter().filter_map(of_the_newest).collect();
    let mut run = Run {
        seed,
        seen,
        pool,
        drawn: Drawn::new(seed ^ 0x7472_6163_6b65_6421),
        kernel: Kernel::new(4096),
        reference: Reference::new(lift),
        watches: Vec::new(),
        kept: Vec::new(),
    };
    for (step, op) in ops.iter().enumerate() {
        let step = format!("step {step}");
        if let (_, Some(done)) = run.ask(op, &step) {
            run.committed(&done, &[], &step);
            run.aim(&step);
        }
    }
}

// holds: tracked.misses-nothing
// holds: stamp.covers-change
#[test]
fn a_read_whose_answer_a_commit_changed_recorded_what_it_changed_and_a_stamp_hides_no_change() {
    let mut seen = Seen::default();
    for seed in 1..=200 {
        run(seed, 400, &Drawing::of(&KINDS), &mut seen);
    }
    for seed in 1..=60 {
        run(seed, 600, &Drawing::nested(&KINDS), &mut seen);
    }
    for seed in 1..=6 {
        run(seed, 3_000, &Drawing::deep(&KINDS), &mut seen);
    }
    assert!(seen.changed > 1_000, "{seen:?}");
    assert!(seen.unchanged > 1_000 && seen.unchanged_among_changes > 500, "{seen:?}");
    assert!(seen.may_have > 1_000, "{seen:?}");
    assert!(seen.refused_then_written_on > 500, "{seen:?}");
}

/// Hundreds of trees, so that the catalog is a tree that splits, and a listing of the trees, and a tree made, dropped
/// or named again, meet in it.
// holds: tracked.misses-nothing
// holds: stamp.covers-change
#[test]
fn on_hundreds_of_trees_the_catalog_s_changes_are_recorded_and_seen() {
    let mut seen = Seen::default();
    run(1, 4_000, &Drawing::many_trees(&KINDS), &mut seen);
    assert!(seen.changed > 100 && seen.unchanged > 100, "{seen:?}");
}

/// A tree of 600 rows, its values `value` bytes, some of its rows taken away in one write as `delete` says, and the
/// stamps asked around what went. Where they say a range has not changed since the commit before, no row in it was
/// taken away. Say how many ranges were said unchanged.
fn swept(
    value: usize,
    start: u64,
    length: u64,
    delete: impl Fn(&mut tree::Db<hardwood_sim::Sim>, &dyn Fn(u64) -> Vec<u8>),
) -> usize {
    use hardwood_kernel::tree::At as TreeAt;
    const ROWS: u64 = 600;
    let key = |n: u64| format!("key/{n:05}").into_bytes();
    let mut kernel = Kernel::new(4096);
    let db = kernel.db_mut();
    db.begin().expect("begun");
    for n in 0..ROWS {
        db.put(b"t", &key(n), &vec![n as u8; value]).expect("put");
    }
    db.commit().expect("committed");
    let since = db.seq(TreeAt::Newest).expect("numbered");
    db.begin().expect("begun");
    delete(db, &key);
    db.commit().expect("committed");
    let mut unchanged = 0;
    let cut = (Bound::Included(key(start)), Bound::Excluded(key(start + length)));
    let around = [start.saturating_sub(1), start, start + length / 2, start + length - 1, start + length];
    for n in around {
        for range in [
            (Bound::Included(key(n)), Bound::Included(key(n))),
            (Bound::Excluded(key(n)), Bound::Unbounded),
            (Bound::Unbounded, Bound::Included(key(n))),
            cut.clone(),
        ] {
            let changed = db.changed_since(TreeAt::Newest, b"t", &range, since).expect("asked");
            let deleted = (start..start + length).any(|m| within(&key(m), &range));
            if !changed {
                unchanged += 1;
                assert!(!deleted, "taking {length} from {start} of {value}-byte rows: {range:?} is said unchanged");
            }
        }
    }
    unchanged
}

/// A range delete at every start of a tree of a few leaves, and of one of three levels, and of several lengths, so
/// that some cut whole leaves and subtrees out exactly at their edges, leaving a neighbour that was not rewritten
/// covering their keys: where the stamps say a range has not changed since the commit before, it has not.
// holds: stamp.covers-change
#[test]
fn a_range_delete_at_every_start_and_length_hides_nothing_from_the_stamps() {
    let (mut unchanged, mut cases) = (0, 0);
    // Rows of 40 bytes make a tree of two levels. Rows of 1,200 bytes, three to a leaf, make one of three levels, whose
    // inner branches each have a first child whose keys fall to the next when it goes.
    for (length, value) in [1_u64, 7, 40, 90, 200].into_iter().flat_map(|length| [(length, 40), (length, 1_200)]) {
        for start in 0..600 - length {
            unchanged += swept(value, start, length, |db, key| {
                let cut = (Bound::Included(key(start)), Bound::Excluded(key(start + length)));
                db.delete_range(b"t", &cut).expect("cut");
            });
            cases += 1;
        }
    }
    // An entry whose interval moved is one unit, and a cut moves its neighbours': most ranges near a cut may have
    // changed. Some are still said not to, and each of those is held to the rows.
    assert!(cases > 5_000 && unchanged > 100, "{cases} cases, {unchanged} said unchanged");
}

/// The same, the rows taken away one key at a time, in the order of their keys, the reverse, and from both ends: a
/// leaf emptied one row at a time goes when the last does, and what it leaves behind may be the branch's first child.
// holds: stamp.covers-change
#[test]
fn deletes_one_key_at_a_time_from_either_end_hide_nothing_from_the_stamps() {
    let (mut unchanged, mut cases) = (0, 0);
    for (length, value) in [7_u64, 83, 90].into_iter().flat_map(|length| [(length, 40), (length, 1_200)]) {
        let step = if value == 40 { 1 } else { 5 };
        for start in (0..600 - length).step_by(step) {
            for order in 0..3 {
                unchanged += swept(value, start, length, |db, key| {
                    for at in 0..length {
                        let n = match order {
                            0 => start + at,
                            1 => start + length - 1 - at,
                            _ if at % 2 == 0 => start + at / 2,
                            _ => start + length - 1 - at / 2,
                        };
                        assert!(db.delete(b"t", &key(n)).expect("deleted"));
                    }
                });
                cases += 1;
            }
        }
    }
    assert!(cases > 2_000 && unchanged > 100, "{cases} cases, {unchanged} said unchanged");
}
