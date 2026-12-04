//! The harness held to itself: the reference is the reference, a subject that is wrong in one way is found, and
//! what shows it is made small.

use std::collections::BTreeSet;
use std::ops::Bound;

use hardwood_checks::{Drawing, Subject, differs, draw, hold, shrunk};
use hardwood_reference::{Answer, At, Kind, Op, Reference};

/// A stand-in for the kernel's hash of a key and a value.
fn lift(key: &[u8], value: &[u8]) -> u128 {
    let mixed = key.iter().chain([0xff].iter()).chain(value).fold(0xcbf2_9ce4_8422_2325_u128, |mixed, byte| {
        (mixed ^ u128::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3_0000_0000_0000_013b)
    });
    mixed ^ (mixed >> 64)
}

#[test]
fn the_reference_is_the_reference() {
    hold(|| Reference::new(lift), &Drawing::all(), 1..=40, 300, lift);
}

#[test]
fn the_same_seed_draws_the_same_operations_and_another_seed_others() {
    let drawing = Drawing::all();
    assert_eq!(draw(7, 200, &drawing, lift), draw(7, 200, &drawing, lift));
    assert_ne!(draw(7, 200, &drawing, lift), draw(8, 200, &drawing, lift));
}

/// What is drawn does something: every kind is drawn, answered and, where it can be, refused; keys longer than a
/// page and values of thousands of bytes are among them; and a write is open, marks are set and commits are held
/// for much of a run.
#[test]
fn what_is_drawn_is_of_every_kind_and_mostly_does_something() {
    let drawing = Drawing::all();
    let (mut answered, mut refused) = (BTreeSet::new(), BTreeSet::new());
    let (mut long_keys, mut page_long_keys, mut big_values) = (0, 0, 0);
    let (mut commits, mut deepest, mut most_held) = (0, 0, 0);
    for seed in 1..=60 {
        let mut reference = Reference::new(lift);
        for op in draw(seed, 400, &drawing, lift) {
            if let Op::Put { key, value, .. }
            | Op::InsertIfAbsent { key, value, .. }
            | Op::Append { key, bytes: value, .. } = &op
            {
                // More than a cell of a 4 KiB page holds of a key, and of a value; and more than a page.
                long_keys += usize::from(key.len() > 512);
                page_long_keys += usize::from(key.len() > 4096);
                big_values += usize::from(value.len() > 1024);
            }
            match reference.ask(&op) {
                Answer::Refused(refusal) => refused.insert((op.kind(), refusal)),
                Answer::Committed(_) => {
                    commits += 1;
                    answered.insert(op.kind())
                }
                _ => answered.insert(op.kind()),
            };
            deepest = deepest.max(reference.marks().unwrap_or(0));
            most_held = most_held.max(reference.holds().len());
        }
    }
    assert_eq!(answered.len(), Kind::ALL.len(), "never answered: {answered:?}");
    let refusals: BTreeSet<_> = refused.iter().map(|(_, refusal)| *refusal).collect();
    assert_eq!(refusals.len(), 9, "every refusal there is, given at some time: {refusals:?}");
    assert!(
        long_keys > 20 && page_long_keys > 5 && big_values > 10,
        "{long_keys} long keys, {page_long_keys} longer than a page, {big_values} big values"
    );
    assert!(commits > 300 && deepest >= 3 && most_held >= 3, "{commits} commits, {deepest} marks, {most_held} held");
}

/// Only the kinds asked for are drawn.
#[test]
fn only_the_kinds_the_subject_has_are_drawn() {
    let kinds = [Kind::Begin, Kind::Commit, Kind::Put, Kind::Get];
    let drawn = draw(3, 500, &Drawing::of(&kinds), lift);
    assert!(drawn.iter().all(|op| kinds.contains(&op.kind())));
    for kind in kinds {
        assert!(drawn.iter().any(|op| op.kind() == kind), "{kind:?} was never drawn");
    }
}

/// The reference, wrong in one way.
struct Wrong {
    reference: Reference,
    how: How,
    /// Whether a key has been taken away: what [`How::HashForgetsDeletes`] goes wrong after.
    deleted: bool,
}

#[derive(Clone, Copy, Debug)]
enum How {
    /// A key that is there is counted among those before it.
    RankCountsTheKey,
    /// A rollback keeps what was done, as a release does.
    RollbackKeeps,
    /// A read of a commit that is held reads the newest.
    HeldReadsNewest,
    /// A range that begins after a key begins at it.
    RangeBeginsAtAnExcludedKey,
    /// A scan backward gives its rows forward.
    BackwardIsForward,
    /// A key more than a hundred bytes long is put under its first hundred.
    LongKeysAreCut,
    /// A delete of a range forgets the last key of it.
    RangeDeleteLeavesOne,
    /// Taking a key away does not take what it hashed to out of the tree's hash.
    HashForgetsDeletes,
}

fn begins_at(range: &hardwood_reference::Range) -> hardwood_reference::Range {
    match &range.0 {
        Bound::Excluded(key) => (Bound::Included(key.clone()), range.1.clone()),
        _ => range.clone(),
    }
}

impl Subject for Wrong {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        Ok(self.answer(op))
    }
}

impl Wrong {
    fn answer(&mut self, op: &Op) -> Answer {
        let reference = &mut self.reference;
        match (self.how, op) {
            (How::RankCountsTheKey, Op::Rank { at, tree, key }) => {
                let there = reference.ask(&Op::Get { at: *at, tree: tree.clone(), key: key.clone() });
                match (reference.ask(op), there) {
                    (Answer::Number(before), Answer::Value(Some(_))) => Answer::Number(before + 1),
                    (answer, _) => answer,
                }
            }
            (How::RollbackKeeps, Op::Rollback(mark)) => reference.ask(&Op::Release(*mark)),
            (How::HeldReadsNewest, Op::Get { at: At::Held(handle), tree, key }) => match reference.ask(op) {
                refused @ Answer::Refused(_) => refused,
                _ => {
                    let _ = handle;
                    reference.ask(&Op::Get { at: At::Newest, tree: tree.clone(), key: key.clone() })
                }
            },
            (How::RangeBeginsAtAnExcludedKey, Op::Count { at, tree, range }) => {
                reference.ask(&Op::Count { at: *at, tree: tree.clone(), range: begins_at(range) })
            }
            (How::BackwardIsForward, Op::Scan { at, tree, range, backward: true, limit }) => reference.ask(&Op::Scan {
                at: *at,
                tree: tree.clone(),
                range: range.clone(),
                backward: false,
                limit: *limit,
            }),
            (How::LongKeysAreCut, Op::Put { tree, key, value }) if key.len() > 100 => {
                reference.ask(&Op::Put { tree: tree.clone(), key: key[..100].to_vec(), value: value.clone() })
            }
            (How::RangeDeleteLeavesOne, Op::DeleteRange { tree, range }) => {
                let rows =
                    Op::Scan { at: At::Writing, tree: tree.clone(), range: range.clone(), backward: true, limit: 1 };
                let last = reference.ask(&rows);
                let answer = reference.ask(op);
                if let (Answer::Pairs(last), Answer::Number(_)) = (last, &answer)
                    && let Some((key, value)) = last.into_iter().next()
                {
                    reference.ask(&Op::Put { tree: tree.clone(), key, value });
                }
                answer
            }
            (How::HashForgetsDeletes, Op::ContentHash { at, tree }) => {
                // The hash of what is there, and of one row more that was there once.
                match reference.ask(op) {
                    Answer::Hash(hash) if self.forgot(*at, tree) => Answer::Hash(hash.wrapping_add(1)),
                    answer => answer,
                }
            }
            (How::HashForgetsDeletes, Op::Delete { .. }) => {
                let answer = reference.ask(op);
                self.deleted |= answer == Answer::Was(true);
                answer
            }
            _ => reference.ask(op),
        }
    }
}

impl Wrong {
    fn forgot(&self, at: At, _: &[u8]) -> bool {
        self.deleted && at == At::Writing
    }
}

fn wrong(how: How) -> Wrong {
    Wrong { reference: Reference::new(lift), how, deleted: false }
}

/// Each wrong subject is found within a few seeds, and what shows it shrinks to a list short enough to read that
/// still shows it, with nothing in it that could be taken away.
#[test]
fn a_subject_wrong_in_one_way_is_found_and_what_shows_it_is_made_small() {
    let drawing = Drawing::all();
    for how in [
        How::RankCountsTheKey,
        How::RollbackKeeps,
        How::HeldReadsNewest,
        How::RangeBeginsAtAnExcludedKey,
        How::BackwardIsForward,
        How::LongKeysAreCut,
        How::RangeDeleteLeavesOne,
        How::HashForgetsDeletes,
    ] {
        let make = || wrong(how);
        let found = (1..=200).find_map(|seed| {
            let ops = draw(seed, 400, &drawing, lift);
            differs(&make, &ops, &drawing, lift).map(|_| ops)
        });
        let ops = found.unwrap_or_else(|| panic!("{how:?} was not found in two hundred seeds"));
        let small = shrunk(&make, &ops, &drawing, lift);
        assert!(differs(&make, &small, &drawing, lift).is_some(), "{how:?}: what it shrank to does not differ");
        // A handle is a number given in order, so a read at the tenth hold needs ten holds before it: that is as
        // small as such a list gets, and why the bound is not smaller.
        assert!(small.len() <= 18, "{how:?} took {} operations to show: {small:?}", small.len());
        for without in 0..small.len() {
            let mut fewer = small.clone();
            fewer.remove(without);
            let still = differs(&make, &fewer, &drawing, lift).is_some();
            assert!(!still, "{how:?}: operation {without} of {small:?} could have been taken away");
        }
    }
}

#[test]
#[should_panic(expected = "the subject is not the reference")]
fn holding_a_wrong_subject_panics_with_its_seed_and_what_shows_it() {
    hold(|| wrong(How::RollbackKeeps), &Drawing::all(), 1..=40, 400, lift);
}

/// How large the database a drawing makes gets, over the operations of one seed.
#[derive(Debug, Default)]
struct Made {
    /// The most keys any one tree held at once.
    keys: u64,
    /// The most trees there were at once.
    trees: usize,
    /// The most marks open at once, and how many rollbacks went back to the first of several.
    marks: usize,
    to_the_first: usize,
    /// The most keys one delete of a range took, and the deepest a select reached that found a key.
    cut: u64,
    selected: u64,
    /// The longest stretch of puts of keys each just after or just before the last.
    in_a_row: usize,
    /// The most wide keys a tree held at once, and how many groups they were of.
    wide: usize,
    groups: usize,
}

fn made(seed: u64, steps: usize, drawing: &Drawing) -> Made {
    let all = || (Bound::Unbounded, Bound::Unbounded);
    let mut reference = Reference::new(lift);
    let mut made = Made::default();
    let (mut last, mut in_a_row): (Option<Vec<u8>>, usize) = (None, 0);
    for (step, op) in draw(seed, steps, drawing, lift).into_iter().enumerate() {
        let marks = reference.marks().unwrap_or(0);
        let answer = reference.ask(&op);
        match (&op, &answer) {
            (Op::DeleteRange { .. }, Answer::Number(cut)) => made.cut = made.cut.max(*cut),
            (Op::Select { n, .. }, Answer::Pair(Some(_))) => made.selected = made.selected.max(*n),
            (Op::Rollback(1), Answer::Done) if marks > 1 => made.to_the_first += 1,
            (Op::Put { key, .. }, _) => {
                let next_to = last.as_ref().is_some_and(|last| last.len() == key.len() && last != key && {
                    let (a, b) = (std::str::from_utf8(&last[4..]), std::str::from_utf8(&key[4..]));
                    matches!((a.map(str::parse::<i64>), b.map(str::parse::<i64>)), (Ok(Ok(a)), Ok(Ok(b))) if (a - b).abs() == 1)
                });
                in_a_row = if next_to { in_a_row + 1 } else { 0 };
                made.in_a_row = made.in_a_row.max(in_a_row);
                last = Some(key.clone());
            }
            _ => {}
        }
        made.marks = made.marks.max(reference.marks().unwrap_or(0));
        if step % 250 == 0 && reference.marks().is_some() {
            let Answer::Names(trees) = reference.ask(&Op::Trees { at: At::Writing }) else { panic!() };
            made.trees = made.trees.max(trees.len());
            for tree in trees {
                let count = Op::Count { at: At::Writing, tree: tree.clone(), range: all() };
                let Answer::Number(keys) = reference.ask(&count) else { panic!() };
                made.keys = made.keys.max(keys);
                let wide = (Bound::Included(b"W".to_vec()), Bound::Excluded(b"X".to_vec()));
                let wide = Op::Scan { at: At::Writing, tree, range: wide, backward: false, limit: usize::MAX };
                let Answer::Pairs(wide) = reference.ask(&wide) else { panic!() };
                if wide.len() > made.wide {
                    // Every key of a group shares its first four hundred bytes with the rest of its group and
                    // differs from every other group within its first five.
                    let groups: BTreeSet<&[u8]> = wide.iter().map(|(key, _)| &key[..400]).collect();
                    let starts: BTreeSet<&[u8]> = wide.iter().map(|(key, _)| &key[..5]).collect();
                    assert_eq!(groups.len(), starts.len());
                    (made.wide, made.groups) = (wide.len(), groups.len());
                }
            }
        }
    }
    made
}

/// The deep drawing makes a tree of thousands of leaves: tens of thousands of keys under wide values, put in
/// long runs in order, with ranges of thousands of keys deleted at once and selects that reach far into it.
#[test]
fn the_deep_drawing_makes_one_large_tree_by_runs_in_order() {
    let made = made(1, 60_000, &Drawing::deep(&Kind::ALL));
    assert!(made.keys > 4_000, "{made:?}");
    assert!(made.in_a_row > 200, "{made:?}");
    // A cut of hundreds of keys at once comes in some runs and not others, as a wide range drawn seldom does: the largest
    // of eight runs is held to it.
    let cut = (1..=8).map(|seed| self::made(seed, 60_000, &Drawing::deep(&Kind::ALL)).cut).max().unwrap_or(0);
    assert!(cut > 500, "the largest cut of eight runs is {cut} keys");
    assert!(made.selected > 3_000, "{made:?}");
    // Enough wide keys, in enough groups, for leaves by the hundred whose separators are four hundred bytes.
    assert!(made.wide > 1_500 && made.groups > 150, "{made:?}");
}

#[test]
fn the_drawing_of_many_trees_makes_hundreds_and_the_nested_one_goes_six_marks_deep() {
    let many = made(1, 20_000, &Drawing::many_trees(&Kind::ALL));
    assert!(many.trees > 300, "{many:?}");
    let nested = made(1, 6_000, &Drawing::nested(&Kind::ALL));
    assert!(nested.marks >= 6 && nested.to_the_first > 20, "{nested:?}");
}

/// A subject that is the reference until a tree is large, and then loses a key: found by the deep drawing, which
/// reads everything only every few hundred operations, and shrunk all the same.
struct WrongWhenLarge(Reference);

impl Subject for WrongWhenLarge {
    fn ask(&mut self, op: &Op) -> Result<Answer, String> {
        let answer = self.0.ask(op);
        if let Op::Put { tree, key, .. } = op {
            let all = (Bound::Unbounded, Bound::Unbounded);
            let count = self.0.ask(&Op::Count { at: At::Writing, tree: tree.clone(), range: all });
            if count == Answer::Number(3_000) {
                self.0.ask(&Op::Delete { tree: tree.clone(), key: key.clone() });
            }
        }
        Ok(answer)
    }
}

#[test]
fn a_subject_wrong_only_in_a_large_tree_is_found_by_the_deep_drawing() {
    let kinds = [Kind::Begin, Kind::Commit, Kind::Put, Kind::Delete, Kind::Get, Kind::Scan, Kind::Count, Kind::Trees];
    let drawing = Drawing::deep(&kinds);
    let make = || WrongWhenLarge(Reference::new(lift));
    let ops = draw(1, 20_000, &drawing, lift);
    let difference = differs(&make, &ops, &drawing, lift).expect("it loses a key at three thousand");
    // Found at the read of everything after the put that lost it, or at a read of that key before then.
    assert!(difference.after > 3_000, "{difference}");
    // The small drawing never makes a tree that large, and so never finds it.
    let small = Drawing::of(&kinds);
    assert!((1..=20).all(|seed| differs(&make, &draw(seed, 400, &small, lift), &small, lift).is_none()));
}
