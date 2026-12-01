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
            if let Op::Put { key, value, .. } | Op::InsertIfAbsent { key, value, .. } = &op {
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
    fn ask(&mut self, op: &Op) -> Answer {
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
        let found = (1..=40).find_map(|seed| {
            let ops = draw(seed, 400, &drawing, lift);
            differs(&make, &ops, &drawing.kinds, lift).map(|_| ops)
        });
        let ops = found.unwrap_or_else(|| panic!("{how:?} was not found in forty seeds"));
        let small = shrunk(&make, &ops, &drawing.kinds, lift);
        assert!(differs(&make, &small, &drawing.kinds, lift).is_some(), "{how:?}: what it shrank to does not differ");
        // A handle is a number given in order, so a read at the eighth hold needs eight holds before it: that is
        // as small as such a list gets, and why the bound is not smaller.
        assert!(small.len() <= 16, "{how:?} took {} operations to show: {small:?}", small.len());
        for without in 0..small.len() {
            let mut fewer = small.clone();
            fewer.remove(without);
            let still = differs(&make, &fewer, &drawing.kinds, lift).is_some();
            assert!(!still, "{how:?}: operation {without} of {small:?} could have been taken away");
        }
    }
}

#[test]
#[should_panic(expected = "the subject is not the reference")]
fn holding_a_wrong_subject_panics_with_its_seed_and_what_shows_it() {
    hold(|| wrong(How::RollbackKeeps), &Drawing::all(), 1..=40, 400, lift);
}
