//! The kernel held to the reference.
//!
//! `hardwood-reference` is the contract as the simplest program that meets it. This asks the same operations of
//! the reference and of something else, a [`Subject`], and says where they first answer differently:
//!
//! - [`draw`] makes operations from a seed, of the kinds it is told the subject has, steering by what the
//!   reference holds so that most of them do something and some of each are refused. A [`Drawing`] says what
//!   shape of database they make: small trees that meet, one deep tree, many trees, or deep marks.
//! - [`differs`] asks a list of operations of a fresh reference and a fresh subject. After each, it reads
//!   everything a read can see from both, so that a difference is found where it is made and not where a later
//!   read happens on it.
//! - [`shrunk`] takes operations away from a list that differs for as long as it still does, so that what is
//!   reported is a handful of operations and not a thousand.
//! - [`hold`] is the three together over a range of seeds, and panics with the seed and the small list.
//!
//! A failure names its seed. A seed that ever failed is kept, with the list it shrank to, and run for ever.

pub mod bytes;
pub mod kernel;
pub mod runs;
pub mod walk;

use std::fmt;
use std::ops::Bound;

use hardwood_reference::{Answer, At, Field, Kind, Layout, Op, Range, Reference};

/// Something that answers operations: the kernel behind what makes it one, or the reference itself.
pub trait Subject {
    /// Do `op`, and say what it answers.
    ///
    /// # Errors
    ///
    /// What went wrong, if the subject failed in a way that is no answer of the contract's: a page it could not
    /// read, a file it found damaged. The reference never does, so this is always a difference.
    fn ask(&mut self, op: &Op) -> Result<Answer, String>;
}

impl Subject for Reference {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        Ok(Reference::ask(self, op))
    }
}

/// A source of numbers that gives the same ones for the same seed, on every system: splitmix64.
#[derive(Clone, Debug)]
pub struct Drawn(u64);

impl Drawn {
    /// The source for `seed`.
    pub fn new(seed: u64) -> Drawn {
        Drawn(seed)
    }

    /// The next number.
    pub fn number(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    /// A number below `bound`, which is above zero.
    pub fn below(&mut self, bound: u64) -> u64 {
        ((u128::from(self.number()) * u128::from(bound)) >> 64) as u64
    }

    /// True one time in `one_in`.
    pub fn once_in(&mut self, one_in: u64) -> bool {
        self.below(one_in) == 0
    }

    /// One of `these`, which are not none.
    fn of<T: Clone>(&mut self, these: &[T]) -> T {
        these[self.below(these.len() as u64) as usize].clone()
    }
}

/// What is drawn: which kinds of operation, and what shape the database they make has.
///
/// Three shapes are worth drawing, and no one drawing makes them all. [`Drawing::all`] makes a few small trees
/// whose keys meet, so that every operation and every refusal comes up against the others often. That never
/// makes a tree deep. [`Drawing::deep`] makes one tree of thousands of leaves under levels of branch, by runs of
/// puts and deletes in rising and falling order, which is how a tree's edges split and empty.
/// [`Drawing::many_trees`] makes hundreds of trees, so that the catalog is itself a tree that splits.
#[derive(Clone, Debug)]
pub struct Drawing {
    /// The kinds of operation the subject has. Only these are drawn.
    pub kinds: Vec<Kind>,
    /// How many names a tree is drawn from, besides one that is long.
    pub names: u64,
    /// How many keys the ordinary keys are drawn from: a start, and a number of this many.
    pub keys: u64,
    /// One key in this many is long: longer than a cell of a page holds, and now and then than a page. Never, if
    /// zero.
    pub long_key_one_in: u64,
    /// The bytes of an ordinary value, least and most.
    pub value: (usize, usize),
    /// The most bytes a long key or a big value has.
    pub longest: usize,
    /// One operation in this many begins a run: so many puts or deletes of keys one after another, in rising or
    /// falling order. Never, if zero.
    pub run_one_in: u64,
    /// The most operations a run has.
    pub run: u64,
    /// One run in this many is of wide keys: keys in small groups, each group's keys sharing a start of hundreds
    /// of bytes that no other group has. A group is a few leaves. A leaf within a group stores the start once and
    /// holds its keys, but the separator between two leaves of one group is the whole start, and a branch is
    /// over leaves of several groups and can store none of it once. So its entries are wide and few, and a few
    /// thousand such keys are a tree three levels of branch deep. Never, if zero.
    pub wide_one_in: u64,
    /// How many groups of wide keys there are, and how many keys a group has. A run goes on from one group into
    /// the next.
    pub wide: (u64, u64),
    /// How many marks a write is taken to: while it has fewer, a mark is set more often than it is drawn.
    pub marks: usize,
    /// Kinds of operation drawn seldom: one time in [`Drawing::seldom_one_in`] of the times they come up. A tree
    /// does not grow large while it is dropped, or the write that grew it given up, as often as it is put into.
    pub seldom: Vec<Kind>,
    /// How seldom.
    pub seldom_one_in: u64,
    /// One bound of a range in this many is no bound at all. A range with none at either end is the whole tree.
    pub unbounded_one_in: u64,
    /// Everything is read from both sides after every so many operations, and after the last. One is after each.
    pub sweep_every: usize,
}

impl Drawing {
    /// Every kind of operation, on a few small trees whose keys meet.
    pub fn all() -> Drawing {
        Drawing::of(&Kind::ALL)
    }

    /// These kinds of operation, on a few small trees whose keys meet.
    pub fn of(kinds: &[Kind]) -> Drawing {
        Drawing {
            kinds: kinds.to_vec(),
            names: 4,
            keys: 48,
            long_key_one_in: 24,
            value: (4, 31),
            longest: 20_000,
            run_one_in: 0,
            run: 0,
            wide_one_in: 0,
            wide: (0, 0),
            marks: 3,
            seldom: Vec::new(),
            seldom_one_in: 1,
            unbounded_one_in: 4,
            sweep_every: 1,
        }
    }

    /// These kinds, on one tree made deep: keys from a hundred thousand, values that fill a quarter of a page or
    /// less, and runs of puts and deletes in order. Over a hundred thousand operations it comes to some thousands
    /// of leaves of 4 KiB. One run in two is of wide keys, whose separators are hundreds of bytes, so that the
    /// tree is three levels of branch deep within tens of thousands of operations and not hundreds of thousands.
    /// What takes a whole tree away, or much of one, is drawn seldom. Everything is read every few hundred operations, since it is
    /// the whole database each time.
    pub fn deep(kinds: &[Kind]) -> Drawing {
        Drawing {
            names: 1,
            keys: 100_000,
            long_key_one_in: 200,
            value: (200, 1000),
            run_one_in: 12,
            run: 400,
            wide_one_in: 2,
            wide: (300, 16),
            seldom: vec![Kind::Drop, Kind::Swap, Kind::Rename, Kind::Abort, Kind::Rollback, Kind::DeleteRange],
            seldom_one_in: 25,
            unbounded_one_in: 40,
            sweep_every: 500,
            ..Drawing::of(kinds)
        }
    }

    /// These kinds, on hundreds of trees of a few keys each, so that the catalog is a tree that splits.
    pub fn many_trees(kinds: &[Kind]) -> Drawing {
        Drawing {
            names: 600,
            keys: 12,
            seldom: vec![Kind::Drop, Kind::Abort, Kind::Rollback],
            seldom_one_in: 25,
            sweep_every: 200,
            ..Drawing::of(kinds)
        }
    }

    /// These kinds, with a write taken to six marks, and rolled back to its first as often as to its last.
    pub fn nested(kinds: &[Kind]) -> Drawing {
        Drawing { marks: 6, ..Drawing::of(kinds) }
    }
}

/// A run under way: keys one after another, each put or each deleted.
#[derive(Clone, Debug)]
struct Run {
    tree: Vec<u8>,
    /// Whether it is of wide keys: `next` is then a key's place among all of them, group after group.
    wide: bool,
    next: u64,
    rising: bool,
    puts: bool,
    left: u64,
}

/// What draws operations: a source of numbers, what to draw, and a run if one is under way.
#[derive(Clone, Debug)]
pub struct Drawer {
    drawn: Drawn,
    drawing: Drawing,
    run: Option<Run>,
}

/// The digits a key's number is written in: as many as the largest number has, so that keys are in the order of
/// their numbers.
fn digits(keys: u64) -> usize {
    keys.saturating_sub(1).max(1).ilog10() as usize + 1
}

impl Drawer {
    /// A drawer of `drawing` from `seed`.
    pub fn new(seed: u64, drawing: &Drawing) -> Drawer {
        Drawer { drawn: Drawn::new(seed), drawing: drawing.clone(), run: None }
    }

    /// A tree's name: one of a few, so that operations meet, or now and then one that is long.
    fn name(&mut self) -> Vec<u8> {
        let (drawn, drawing) = (&mut self.drawn, &self.drawing);
        if drawing.long_key_one_in != 0 && drawn.once_in(40) {
            return vec![b'n'; 1 + drawn.below(drawing.longest as u64 / 4) as usize];
        }
        format!("t{:0width$}", drawn.below(drawing.names), width = digits(drawing.names)).into_bytes()
    }

    /// How many bytes the keys of a group of wide keys share: most of what a cell of a 4 KiB page may hold of a key.
    const WIDE: usize = 400;

    /// The wide key at a place in a group. A group's start begins with the group's number, so that groups differ
    /// from their first bytes, and goes on with bytes of its own.
    fn wide(group: u64, place: u64) -> Vec<u8> {
        let mut key = format!("W{group:04}/").into_bytes();
        let mut mixed = Drawn::new(group);
        key.extend((key.len()..Self::WIDE).map(|_| b'a' + mixed.below(26) as u8));
        key.extend(format!("/{place:04}").into_bytes());
        key
    }

    /// The ordinary key of a number.
    fn numbered(&self, number: u64) -> Vec<u8> {
        format!("key/{number:0width$}", width = digits(self.drawing.keys)).into_bytes()
    }

    /// A key: one of the ordinary keys, which share a start and so meet and share prefixes; or long, with a long
    /// start shared with other long keys, so that telling two apart means reading past what a page holds of
    /// them; or now and then of no bytes.
    fn key(&mut self) -> Vec<u8> {
        let drawing = &self.drawing;
        if drawing.long_key_one_in != 0 && self.drawn.once_in(drawing.long_key_one_in) {
            let shared = [200, 600, 5000][self.drawn.below(3) as usize].min(drawing.longest);
            let mut key = vec![b'L'; shared];
            key.extend((0..self.drawn.below(4)).map(|_| b'0' + self.drawn.below(3) as u8));
            return key;
        }
        if self.drawn.once_in(200) {
            return Vec::new();
        }
        let number = self.drawn.below(self.drawing.keys);
        self.numbered(number)
    }

    /// A value: usually of the ordinary length, now and then too short for a field a tree keeps a summary of,
    /// and now and then big.
    fn value(&mut self) -> Vec<u8> {
        let (drawn, drawing) = (&mut self.drawn, &self.drawing);
        let (least, most) = drawing.value;
        let len = match drawn.below(30) {
            0 => 1 + drawn.below(drawing.longest as u64) as usize,
            1 => drawn.below(3) as usize,
            _ => least + drawn.below((most - least + 1) as u64) as usize,
        };
        (0..len).map(|_| drawn.number() as u8).collect()
    }

    fn bound(&mut self) -> Bound<Vec<u8>> {
        if self.drawn.once_in(self.drawing.unbounded_one_in.max(1)) {
            return Bound::Unbounded;
        }
        if self.drawn.once_in(3) { Bound::Excluded(self.key()) } else { Bound::Included(self.key()) }
    }

    /// A range. Among few keys, two bounds drawn apart. Among many, a start and a width, the width as likely to
    /// be a handful of keys as thousands: wide enough at times to cut whole subtrees out of a deep tree, and not
    /// so wide so often that the tree never grows deep.
    fn range(&mut self) -> Range {
        if self.drawing.keys < 1000 || self.drawn.once_in(self.drawing.unbounded_one_in.max(1)) {
            return (self.bound(), self.bound());
        }
        let start = self.drawn.below(self.drawing.keys);
        let width = 1 << self.drawn.below(16);
        let (start, end) = (self.numbered(start), self.numbered((start + width).min(self.drawing.keys - 1)));
        let ends = |drawn: &mut Drawn, key| if drawn.once_in(3) { Bound::Excluded(key) } else { Bound::Included(key) };
        (ends(&mut self.drawn, start), ends(&mut self.drawn, end))
    }

    /// The next operation of a run under way, if one is and a write is open for it.
    fn of_run(&mut self, writing: bool) -> Option<Op> {
        let run = self.run.as_mut().filter(|_| writing)?;
        let (tree, number, puts, wide) = (run.tree.clone(), run.next, run.puts, run.wide);
        run.left -= 1;
        let (groups, places) = self.drawing.wide;
        let keys = if wide { groups * places } else { self.drawing.keys };
        let ended = run.left == 0 || if run.rising { number + 1 >= keys } else { number == 0 };
        if ended {
            self.run = None;
        } else if let Some(run) = self.run.as_mut() {
            run.next = if run.rising { number + 1 } else { number - 1 };
        }
        let key = if wide { Self::wide(number / places, number % places) } else { self.numbered(number) };
        Some(if puts { Op::Put { tree, key, value: self.value() } } else { Op::Delete { tree, key } })
    }

    /// The next operation, of one of the kinds drawn, steered by what the reference holds: a write is begun when
    /// none is open more often than it is asked for again; a mark, a handle or a tree that is named is usually
    /// one that is there. Not always, so that every refusal is drawn too.
    pub fn op(&mut self, reference: &mut Reference) -> Op {
        let writing = reference.marks().is_some();
        let marks = reference.marks().unwrap_or(0);
        let holds = reference.holds();
        let has = |drawing: &Drawing, kind| drawing.kinds.contains(&kind);
        if let Some(op) = self.of_run(writing) {
            return op;
        }
        let run_kinds = has(&self.drawing, Kind::Put) && has(&self.drawing, Kind::Delete);
        if writing && run_kinds && self.drawing.run_one_in != 0 && self.drawn.once_in(self.drawing.run_one_in) {
            let (groups, places) = self.drawing.wide;
            let wide =
                self.drawing.wide_one_in != 0 && groups * places != 0 && self.drawn.once_in(self.drawing.wide_one_in);
            let run = Run {
                tree: self.name(),
                wide,
                next: self.drawn.below(if wide { groups * places } else { self.drawing.keys }),
                rising: self.drawn.once_in(2),
                // Two runs of puts to one of deletes, so that a tree grows.
                puts: !self.drawn.once_in(3),
                left: 1 + self.drawn.below(self.drawing.run),
            };
            self.run = Some(run);
            return self.of_run(true).expect("a run just begun has an operation");
        }
        if writing && marks < self.drawing.marks && has(&self.drawing, Kind::Savepoint) && self.drawn.once_in(6) {
            return Op::Savepoint;
        }
        loop {
            let kind = self.drawn.of(&self.drawing.kinds);
            // What cannot be done now is drawn one time in eight of the times it comes up, and passed over the
            // rest.
            let apt = match kind {
                Kind::Begin => !writing,
                Kind::Hold => holds.len() < 4,
                Kind::LetGo => !holds.is_empty(),
                Kind::Rollback | Kind::Release => marks > 0,
                kind if kind.reads() => true,
                _ => writing,
            };
            if !apt && !self.drawn.once_in(8) {
                continue;
            }
            if self.drawing.seldom.contains(&kind) && !self.drawn.once_in(self.drawing.seldom_one_in.max(1)) {
                continue;
            }
            let drawn = &mut self.drawn;
            let at = match drawn.below(8) {
                0..=3 if writing => At::Writing,
                4 | 5 if !holds.is_empty() => At::Held(drawn.of(&holds)),
                6 => At::Held(drawn.below(6)),
                _ => At::Newest,
            };
            // A mark that is there, the first of them as often as any other; or now and then one that is not.
            let mark = match (marks as u64, drawn.below(8)) {
                (0, _) | (_, 0) => drawn.below(marks as u64 + 2),
                (_, 1..=3) => 1,
                (marks, _) => 1 + drawn.below(marks),
            };
            let handle = if !holds.is_empty() && !drawn.once_in(8) { drawn.of(&holds) } else { drawn.below(8) };
            let (tree, key, value) = (self.name(), self.key(), self.value());
            return match kind {
                Kind::Begin => Op::Begin,
                Kind::Commit => Op::Commit,
                Kind::Abort => Op::Abort,
                Kind::Hold => Op::Hold,
                Kind::LetGo => Op::LetGo(handle),
                Kind::Savepoint => Op::Savepoint,
                Kind::Rollback => Op::Rollback(mark as usize),
                Kind::Release => Op::Release(mark as usize),
                Kind::Create => {
                    let field = |drawn: &mut Drawn, widest: u64| Field {
                        at: drawn.below(3) as u16,
                        width: if drawn.once_in(10) { drawn.below(20) as u8 } else { 1 + drawn.below(widest) as u8 },
                    };
                    let sum = self.drawn.once_in(2).then(|| field(&mut self.drawn, 8));
                    let least_and_greatest = self.drawn.once_in(2).then(|| field(&mut self.drawn, 16));
                    Op::Create { tree, layout: Layout { sum, least_and_greatest } }
                }
                Kind::Drop => Op::Drop { tree },
                Kind::Rename => Op::Rename { from: tree, to: self.name() },
                Kind::Swap => Op::Swap { one: tree, other: self.name() },
                Kind::Put => Op::Put { tree, key, value },
                Kind::Append => Op::Append { tree, key, bytes: value },
                Kind::InsertIfAbsent => Op::InsertIfAbsent { tree, key, value },
                Kind::CompareAndPut => {
                    // What is expected is what is there, as often as not: otherwise it would nearly never be done.
                    let held = reference.ask(&Op::Get { at: At::Writing, tree: tree.clone(), key: key.clone() });
                    let expected = match (held, self.drawn.below(4)) {
                        (Answer::Value(held), 0 | 1) => held,
                        (_, 2) => None,
                        _ => Some(value.clone()),
                    };
                    Op::CompareAndPut { tree, key, expected, new: (!self.drawn.once_in(3)).then_some(value) }
                }
                Kind::Delete => Op::Delete { tree, key },
                Kind::DeleteRange => Op::DeleteRange { tree, range: self.range() },
                Kind::Trees => Op::Trees { at },
                Kind::Get => Op::Get { at, tree, key },
                Kind::Scan => {
                    let limit = if self.drawn.once_in(4) { usize::MAX } else { self.drawn.below(6) as usize };
                    Op::Scan { at, tree, range: self.range(), backward: self.drawn.once_in(2), limit }
                }
                Kind::Count => Op::Count { at, tree, range: self.range() },
                Kind::Rank => Op::Rank { at, tree, key },
                Kind::Select => {
                    // Anywhere in the tree, and a little past its end.
                    let all = (Bound::Unbounded, Bound::Unbounded);
                    let count = reference.ask(&Op::Count { at, tree: tree.clone(), range: all });
                    let Answer::Number(count) = count else { return Op::Select { at, tree, n: self.drawn.below(12) } };
                    Op::Select { at, tree, n: self.drawn.below(count + 3) }
                }
                Kind::Sum => Op::Sum { at, tree, range: self.range() },
                Kind::LeastAndGreatest => Op::LeastAndGreatest { at, tree, range: self.range() },
                Kind::ContentHash => Op::ContentHash { at, tree },
            };
        }
    }
}

/// `steps` operations drawn from `seed`, each steered by what a reference that was asked the ones before holds.
pub fn draw(seed: u64, steps: usize, drawing: &Drawing, lift: fn(&[u8], &[u8]) -> u128) -> Vec<Op> {
    let mut drawer = Drawer::new(seed, drawing);
    let mut reference = Reference::new(lift);
    let mut ops = Vec::with_capacity(steps);
    for _ in 0..steps {
        let op = drawer.op(&mut reference);
        reference.ask(&op);
        ops.push(op);
    }
    ops
}

/// Where a subject first answered other than the reference.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Difference {
    /// How many operations had been asked before the one that showed it.
    pub after: usize,
    /// The operation whose answers differ: one of the list, or a read made of both after one of the list.
    pub op: Op,
    /// What the reference answered.
    pub reference: Answer,
    /// What the subject answered, or how it failed.
    pub subject: Result<Answer, String>,
}

/// An answer cut to a length a person reads: a value of thousands of bytes says how long it is.
fn brief(said: &str) -> String {
    if said.len() <= 400 { said.to_string() } else { format!("{} ... ({} bytes of it)", &said[..400], said.len()) }
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "after {} operations, {}", self.after, brief(&format!("{:?}", self.op)))?;
        writeln!(f, "  the reference answers  {}", brief(&format!("{:?}", self.reference)))?;
        match &self.subject {
            Ok(answer) => write!(f, "  the subject answers    {}", brief(&format!("{answer:?}"))),
            Err(failed) => write!(f, "  the subject failed     {}", brief(failed)),
        }
    }
}

/// Every read of everything a read can see, as the reference stands: the trees and, of each, its rows, its count,
/// the summaries it keeps and its content hash, of the newest commit, of each commit held, and of the write if one is open.
pub(crate) fn sweep(reference: &mut Reference, kinds: &[Kind]) -> Vec<Op> {
    let has = |kind| kinds.contains(&kind);
    let all = || (Bound::Unbounded, Bound::Unbounded);
    let held = reference.holds().into_iter().map(At::Held);
    let ats: Vec<At> = std::iter::once(At::Newest).chain(held).chain(reference.marks().map(|_| At::Writing)).collect();
    let mut reads = Vec::new();
    for at in ats {
        let names = Op::Trees { at };
        let Answer::Names(trees) = reference.ask(&names) else { continue };
        if has(Kind::Trees) {
            reads.push(names);
        }
        for tree in trees {
            if has(Kind::Scan) {
                reads.push(Op::Scan { at, tree: tree.clone(), range: all(), backward: false, limit: usize::MAX });
            }
            if has(Kind::Count) {
                reads.push(Op::Count { at, tree: tree.clone(), range: all() });
            }
            if has(Kind::Sum) {
                reads.push(Op::Sum { at, tree: tree.clone(), range: all() });
            }
            if has(Kind::LeastAndGreatest) {
                reads.push(Op::LeastAndGreatest { at, tree: tree.clone(), range: all() });
            }
            if has(Kind::ContentHash) {
                reads.push(Op::ContentHash { at, tree });
            }
        }
    }
    reads
}

/// Ask `ops` of a fresh reference and of a fresh subject, and after every so many of them, and after the last,
/// read everything from both. The first operation or read they answer differently, if there is one.
pub fn differs<S: Subject>(
    make: &impl Fn() -> S,
    ops: &[Op],
    drawing: &Drawing,
    lift: fn(&[u8], &[u8]) -> u128,
) -> Option<Difference> {
    let mut reference = Reference::new(lift);
    let mut subject = make();
    for (after, op) in ops.iter().enumerate() {
        let answers = (reference.ask(op), subject.ask(op));
        if answers.1.as_ref() != Ok(&answers.0) {
            return Some(Difference { after, op: op.clone(), reference: answers.0, subject: answers.1 });
        }
        if (after + 1) % drawing.sweep_every.max(1) != 0 && after + 1 != ops.len() {
            continue;
        }
        for read in sweep(&mut reference, &drawing.kinds) {
            let answers = (reference.ask(&read), subject.ask(&read));
            if answers.1.as_ref() != Ok(&answers.0) {
                return Some(Difference { after: after + 1, op: read, reference: answers.0, subject: answers.1 });
            }
        }
    }
    None
}

/// A list that still differs, with every operation taken away that can be: runs of them first, then one at a
/// time, until taking any one away leaves a list that no longer differs.
pub fn shrunk<S: Subject>(
    make: &impl Fn() -> S,
    ops: &[Op],
    drawing: &Drawing,
    lift: fn(&[u8], &[u8]) -> u128,
) -> Vec<Op> {
    // Shrinking reads everything after each operation, however seldom the drawing does: the list is short by
    // then, and what is wanted is the operation that made the difference and not a later one that met it.
    let found = differs(make, ops, drawing, lift);
    let drawing = &Drawing { sweep_every: 1, ..drawing.clone() };
    let differ = |ops: &[Op]| differs(make, ops, drawing, lift).is_some();
    let mut ops = ops.to_vec();
    // Nothing after the operation that showed it is needed.
    if let Some(difference) = found {
        ops.truncate((difference.after + 1).min(ops.len()));
    }
    let mut run = ops.len().div_ceil(2).max(1);
    loop {
        let mut at = 0;
        let mut took = false;
        while at < ops.len() {
            let mut without = ops.clone();
            without.drain(at..(at + run).min(ops.len()));
            if differ(&without) {
                ops = without;
                took = true;
            } else {
                at += run;
            }
        }
        if run == 1 && !took {
            return ops;
        }
        run = if took { run } else { run.div_ceil(2) };
    }
}

/// Whether a list that differs is made small before it is reported: it is, unless `HARDWOOD_NO_SHRINK` is set.
///
/// Making a list small asks it of a fresh subject hundreds of times, which is minutes where the subject is wrong
/// everywhere, as a mutant of the kernel is. A run of mutants only needs to know that a check fails, and sets
/// this so that it fails at once.
#[must_use]
pub fn shrinks() -> bool {
    std::env::var_os("HARDWOOD_NO_SHRINK").is_none()
}

/// Hold a subject to the reference over operations drawn from each of `seeds`.
///
/// # Panics
///
/// At the first seed whose operations the two answer differently, with the seed, the operations it shrank to,
/// and the difference.
pub fn hold<S: Subject>(
    make: impl Fn() -> S,
    drawing: &Drawing,
    seeds: std::ops::RangeInclusive<u64>,
    steps: usize,
    lift: fn(&[u8], &[u8]) -> u128,
) {
    for seed in seeds {
        let ops = draw(seed, steps, drawing, lift);
        let Some(found) = differs(&make, &ops, drawing, lift) else { continue };
        assert!(shrinks(), "seed {seed}: the subject is not the reference, and the list was not made small.\n{found}");
        let small = shrunk(&make, &ops, drawing, lift);
        let each = Drawing { sweep_every: 1, ..drawing.clone() };
        let difference = differs(&make, &small, &each, lift).expect("what it shrank to still differs");
        let listed: Vec<String> = small.iter().map(|op| format!("  {}", brief(&format!("{op:?}")))).collect();
        panic!(
            "seed {seed}: the subject is not the reference. {} operations show it, of {steps} drawn:\n{}\n{difference}",
            small.len(),
            listed.join("\n")
        );
    }
}
