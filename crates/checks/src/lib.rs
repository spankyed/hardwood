//! The kernel held to the reference.
//!
//! `hardwood-reference` is the contract as the simplest program that meets it. This asks the same operations of
//! the reference and of something else, a [`Subject`], and says where they first answer differently:
//!
//! - [`draw`] makes operations from a seed, of the kinds it is told the subject has, steering by what the
//!   reference holds so that most of them do something and some of each are refused.
//! - [`differs`] asks a list of operations of a fresh reference and a fresh subject. After each, it reads
//!   everything a read can see from both, so that a difference is found where it is made and not where a later
//!   read happens on it.
//! - [`shrunk`] takes operations away from a list that differs for as long as it still does, so that what is
//!   reported is a handful of operations and not a thousand.
//! - [`hold`] is the three together over a range of seeds, and panics with the seed and the small list.
//!
//! A failure names its seed. A seed that ever failed is kept, with the list it shrank to, and run for ever.

use std::fmt;
use std::ops::Bound;

use hardwood_reference::{Answer, At, Field, Kind, Layout, Op, Range, Reference};

/// Something that answers operations: the kernel behind what makes it one, or the reference itself.
pub trait Subject {
    /// Do `op`, and say what it answers.
    fn ask(&mut self, op: &Op) -> Answer;
}

impl Subject for Reference {
    fn ask(&mut self, op: &Op) -> Answer {
        Reference::ask(self, op)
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

/// What is drawn: which kinds of operation, and how large things get.
#[derive(Clone, Debug)]
pub struct Drawing {
    /// The kinds of operation the subject has. Only these are drawn.
    pub kinds: Vec<Kind>,
    /// One key in this many is long: longer than a cell of a page holds, and now and then than a page.
    pub long_key_one_in: u64,
    /// The most bytes a long key or a big value has.
    pub longest: usize,
}

impl Drawing {
    /// Every kind of operation.
    pub fn all() -> Drawing {
        Drawing::of(&Kind::ALL)
    }

    /// These kinds of operation.
    pub fn of(kinds: &[Kind]) -> Drawing {
        Drawing { kinds: kinds.to_vec(), long_key_one_in: 24, longest: 20_000 }
    }
}

/// The trees an operation is likely to name: a few, so that operations meet, and one that is long.
fn name(drawn: &mut Drawn, drawing: &Drawing) -> Vec<u8> {
    match drawn.below(40) {
        0 => vec![b'n'; 1 + drawn.below(drawing.longest as u64 / 4) as usize],
        pick => vec![b"abcd"[pick as usize % 4]],
    }
}

/// A key: short and of few letters, so that keys collide and share prefixes; or long, with a long start shared
/// with other long keys, so that telling two apart means reading past what a page holds of them.
fn key(drawn: &mut Drawn, drawing: &Drawing) -> Vec<u8> {
    if drawn.once_in(drawing.long_key_one_in) {
        let shared = [200, 600, 5000][drawn.below(3) as usize].min(drawing.longest);
        let mut key = vec![b'L'; shared];
        key.extend((0..drawn.below(4)).map(|_| b'0' + drawn.below(3) as u8));
        return key;
    }
    let starts: [&[u8]; 4] = [b"", b"k", b"key/", b"key/long/prefix/"];
    let mut key = drawn.of(&starts).to_vec();
    key.extend((0..drawn.below(4)).map(|_| b'0' + drawn.below(4) as u8));
    key
}

/// A value: usually a few bytes and long enough for a field a tree keeps a summary of, now and then too short
/// for one, and now and then big.
fn value(drawn: &mut Drawn, drawing: &Drawing) -> Vec<u8> {
    let len = match drawn.below(30) {
        0 => 1 + drawn.below(drawing.longest as u64) as usize,
        1 | 2 => drawn.below(3) as usize,
        _ => 4 + drawn.below(28) as usize,
    };
    (0..len).map(|_| drawn.number() as u8).collect()
}

fn bound(drawn: &mut Drawn, drawing: &Drawing) -> Bound<Vec<u8>> {
    match drawn.below(4) {
        0 => Bound::Unbounded,
        1 | 2 => Bound::Included(key(drawn, drawing)),
        _ => Bound::Excluded(key(drawn, drawing)),
    }
}

fn range(drawn: &mut Drawn, drawing: &Drawing) -> Range {
    (bound(drawn, drawing), bound(drawn, drawing))
}

/// The next operation, of one of the kinds drawn, steered by what the reference holds: a write is begun when
/// none is open more often than it is asked for again; a mark, a handle or a tree that is named is usually one
/// that is there. Not always, so that every refusal is drawn too.
pub fn draw_one(drawn: &mut Drawn, drawing: &Drawing, reference: &Reference) -> Op {
    let writing = reference.marks().is_some();
    let marks = reference.marks().unwrap_or(0) as u64;
    let holds = reference.holds();
    loop {
        let kind = drawn.of(&drawing.kinds);
        // What cannot be done now is drawn one time in eight of the times it comes up, and passed over the rest.
        let apt = match kind {
            Kind::Begin => !writing,
            Kind::Hold => holds.len() < 4,
            Kind::LetGo => !holds.is_empty(),
            Kind::Rollback | Kind::Release => marks > 0,
            kind if kind.reads() => true,
            _ => writing,
        };
        if !apt && !drawn.once_in(8) {
            continue;
        }
        let at = match drawn.below(8) {
            0..=3 if writing => At::Writing,
            4 | 5 if !holds.is_empty() => At::Held(drawn.of(&holds)),
            6 => At::Held(drawn.below(6)),
            _ => At::Newest,
        };
        let mark = if marks > 0 && !drawn.once_in(8) { 1 + drawn.below(marks) } else { drawn.below(marks + 2) };
        let handle = if !holds.is_empty() && !drawn.once_in(8) { drawn.of(&holds) } else { drawn.below(8) };
        let (tree, key, value) = (name(drawn, drawing), key(drawn, drawing), value(drawn, drawing));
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
                let sum = drawn.once_in(2).then(|| field(drawn, 8));
                let least_and_greatest = drawn.once_in(2).then(|| field(drawn, 16));
                Op::Create { tree, layout: Layout { sum, least_and_greatest } }
            }
            Kind::Drop => Op::Drop { tree },
            Kind::Rename => Op::Rename { from: tree, to: name(drawn, drawing) },
            Kind::Swap => Op::Swap { one: tree, other: name(drawn, drawing) },
            Kind::Put => Op::Put { tree, key, value },
            Kind::InsertIfAbsent => Op::InsertIfAbsent { tree, key, value },
            Kind::CompareAndPut => {
                // What is expected is what is there, as often as not: otherwise it would nearly never be done.
                let held = reference.clone().ask(&Op::Get { at: At::Writing, tree: tree.clone(), key: key.clone() });
                let expected = match (held, drawn.below(4)) {
                    (Answer::Value(held), 0 | 1) => held,
                    (_, 2) => None,
                    _ => Some(value.clone()),
                };
                Op::CompareAndPut { tree, key, expected, new: (!drawn.once_in(3)).then_some(value) }
            }
            Kind::Delete => Op::Delete { tree, key },
            Kind::DeleteRange => Op::DeleteRange { tree, range: range(drawn, drawing) },
            Kind::Trees => Op::Trees { at },
            Kind::Get => Op::Get { at, tree, key },
            Kind::Scan => {
                let limit = if drawn.once_in(4) { usize::MAX } else { drawn.below(6) as usize };
                Op::Scan { at, tree, range: range(drawn, drawing), backward: drawn.once_in(2), limit }
            }
            Kind::Count => Op::Count { at, tree, range: range(drawn, drawing) },
            Kind::Rank => Op::Rank { at, tree, key },
            Kind::Select => Op::Select { at, tree, n: drawn.below(12) },
            Kind::Sum => Op::Sum { at, tree, range: range(drawn, drawing) },
            Kind::LeastAndGreatest => Op::LeastAndGreatest { at, tree, range: range(drawn, drawing) },
            Kind::ContentHash => Op::ContentHash { at, tree },
        };
    }
}

/// `steps` operations drawn from `seed`, each steered by what a reference that was asked the ones before holds.
pub fn draw(seed: u64, steps: usize, drawing: &Drawing, lift: fn(&[u8], &[u8]) -> u128) -> Vec<Op> {
    let mut drawn = Drawn::new(seed);
    let mut reference = Reference::new(lift);
    let mut ops = Vec::with_capacity(steps);
    for _ in 0..steps {
        let op = draw_one(&mut drawn, drawing, &reference);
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
    /// What the subject answered.
    pub subject: Answer,
}

/// An answer cut to a length a person reads: a value of thousands of bytes says how long it is.
fn brief(said: &str) -> String {
    if said.len() <= 400 { said.to_string() } else { format!("{} ... ({} bytes of it)", &said[..400], said.len()) }
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "after {} operations, {}", self.after, brief(&format!("{:?}", self.op)))?;
        writeln!(f, "  the reference answers  {}", brief(&format!("{:?}", self.reference)))?;
        write!(f, "  the subject answers    {}", brief(&format!("{:?}", self.subject)))
    }
}

/// Every read of everything a read can see, as the reference stands: the trees and, of each, its rows, its count
/// and its content hash, of the newest commit, of each commit held, and of the write if one is open.
fn sweep(reference: &Reference, kinds: &[Kind]) -> Vec<Op> {
    let mut reference = reference.clone();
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
            if has(Kind::ContentHash) {
                reads.push(Op::ContentHash { at, tree });
            }
        }
    }
    reads
}

/// Ask `ops` of a fresh reference and of a fresh subject, and after each of them read everything from both. The
/// first operation or read they answer differently, if there is one.
pub fn differs<S: Subject>(
    make: &impl Fn() -> S,
    ops: &[Op],
    kinds: &[Kind],
    lift: fn(&[u8], &[u8]) -> u128,
) -> Option<Difference> {
    let mut reference = Reference::new(lift);
    let mut subject = make();
    for (after, op) in ops.iter().enumerate() {
        let answers = (reference.ask(op), subject.ask(op));
        if answers.0 != answers.1 {
            return Some(Difference { after, op: op.clone(), reference: answers.0, subject: answers.1 });
        }
        for read in sweep(&reference, kinds) {
            let answers = (reference.ask(&read), subject.ask(&read));
            if answers.0 != answers.1 {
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
    kinds: &[Kind],
    lift: fn(&[u8], &[u8]) -> u128,
) -> Vec<Op> {
    let differ = |ops: &[Op]| differs(make, ops, kinds, lift).is_some();
    let mut ops = ops.to_vec();
    // Nothing after the operation that showed it is needed.
    if let Some(difference) = differs(make, &ops, kinds, lift) {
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
        if differs(&make, &ops, &drawing.kinds, lift).is_none() {
            continue;
        }
        let small = shrunk(&make, &ops, &drawing.kinds, lift);
        let difference = differs(&make, &small, &drawing.kinds, lift).expect("what it shrank to still differs");
        let listed: Vec<String> = small.iter().map(|op| format!("  {}", brief(&format!("{op:?}")))).collect();
        panic!(
            "seed {seed}: the subject is not the reference. {} operations show it, of {steps} drawn:\n{}\n{difference}",
            small.len(),
            listed.join("\n")
        );
    }
}
