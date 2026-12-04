//! What a read touched and what a commit changed: ranges of the keys of named trees, and ranges of the names in the
//! catalog. `docs/design.md` (Change detection) says what each records, and the model of tracked reads
//! (`tracked.rs`) is its proof: a read whose answer a commit changes recorded a range that commit says it changed.
//!
//! A read records as it answers ([`crate::tree::Db::track`]):
//!
//! - a get, its key, there or not;
//! - a scan, from where it began to the last key it read if it stopped at its limit, and its whole range if not:
//!   the keys it passed over are what a key put among them would change;
//! - a count, a sum, the least and greatest and a tree's content hash, their whole range;
//! - a rank, every key before the one asked; a select, every key up to the one found, or the whole tree;
//! - a listing of the trees, every name in the catalog.
//!
//! A read of a tree that is not there records what it asked of that name, which the tree's making then meets.
//!
//! A commit's dirty ranges ([`dirty`]) are the keys it put or took away, the whole range of a range delete, the
//! whole of every tree it made, dropped, named again or swapped, and the name of each tree it made, dropped, named
//! again or swapped in the catalog: both names of a rename and of a swap. A commit that said it maintains says so
//! too. Every read records its tree's name, since its answer is of the tree being there and of its layout, whatever
//! keys it asked of.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::ops::Bound;

use crate::tree::{Bytes, Done, EPOCHS, Range};

/// Ranges of keys of named trees, and of names in the catalog, each kept merged: two that meet or touch are one. Of a
/// commit, also whether it said it maintains.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Ranges {
    trees: BTreeMap<Bytes, Vec<Range>>,
    catalog: Vec<Range>,
    maintains: bool,
}

/// Every key there is.
const ALL: Range = (Bound::Unbounded, Bound::Unbounded);

/// How two lower bounds compare: which begins first.
fn lower(one: &Bound<Bytes>, other: &Bound<Bytes>) -> Ordering {
    match (one, other) {
        (Bound::Unbounded, Bound::Unbounded) => Ordering::Equal,
        (Bound::Unbounded, _) => Ordering::Less,
        (_, Bound::Unbounded) => Ordering::Greater,
        (Bound::Included(a), Bound::Included(b)) | (Bound::Excluded(a), Bound::Excluded(b)) => a.cmp(b),
        (Bound::Included(a), Bound::Excluded(b)) => a.cmp(b).then(Ordering::Less),
        (Bound::Excluded(a), Bound::Included(b)) => a.cmp(b).then(Ordering::Greater),
    }
}

/// How two upper bounds compare: which ends last.
fn upper(one: &Bound<Bytes>, other: &Bound<Bytes>) -> Ordering {
    match (one, other) {
        (Bound::Unbounded, Bound::Unbounded) => Ordering::Equal,
        (Bound::Unbounded, _) => Ordering::Greater,
        (_, Bound::Unbounded) => Ordering::Less,
        (Bound::Included(a), Bound::Included(b)) | (Bound::Excluded(a), Bound::Excluded(b)) => a.cmp(b),
        (Bound::Included(a), Bound::Excluded(b)) => a.cmp(b).then(Ordering::Greater),
        (Bound::Excluded(a), Bound::Included(b)) => a.cmp(b).then(Ordering::Less),
    }
}

/// Whether a range ending at `end` and one beginning at `start` share a key, or leave none between them: a range
/// that ends where the next begins, one of the two holding that key, is one range with it.
fn reaches(end: &Bound<Bytes>, start: &Bound<Bytes>) -> bool {
    match (end, start) {
        (Bound::Unbounded, _) | (_, Bound::Unbounded) => true,
        (Bound::Included(a), Bound::Included(b)) => a >= b,
        (Bound::Included(a), Bound::Excluded(b)) | (Bound::Excluded(a), Bound::Included(b)) => a >= b,
        (Bound::Excluded(a), Bound::Excluded(b)) => a > b,
    }
}

/// Whether a range holds any key at all.
fn holds_any((start, end): &Range) -> bool {
    match (start, end) {
        (Bound::Unbounded, _) | (_, Bound::Unbounded) => true,
        (Bound::Included(a), Bound::Included(b)) => a <= b,
        (Bound::Included(a), Bound::Excluded(b)) | (Bound::Excluded(a), Bound::Included(b)) => a < b,
        // Between two keys there are more, but for a key and the same key with a zero byte after it, which is the
        // next key there can be.
        (Bound::Excluded(a), Bound::Excluded(b)) => {
            a < b && !(b.len() == a.len() + 1 && b.starts_with(a) && b[a.len()] == 0)
        }
    }
}

/// Whether two ranges share a key.
fn meet(one: &Range, other: &Range) -> bool {
    let start = if lower(&one.0, &other.0) == Ordering::Greater { &one.0 } else { &other.0 };
    let end = if upper(&one.1, &other.1) == Ordering::Less { &one.1 } else { &other.1 };
    holds_any(&(start.clone(), end.clone()))
}

/// Put `range` into `ranges`, kept in order of where each begins and merged with every one it meets or touches.
fn add(ranges: &mut Vec<Range>, range: Range) {
    if !holds_any(&range) {
        return;
    }
    let (mut start, mut end) = range;
    let mut kept = Vec::with_capacity(ranges.len() + 1);
    for (held_start, held_end) in ranges.drain(..) {
        if reaches(&held_end, &start) && reaches(&end, &held_start) {
            if lower(&held_start, &start) == Ordering::Less {
                start = held_start;
            }
            if upper(&held_end, &end) == Ordering::Greater {
                end = held_end;
            }
        } else {
            kept.push((held_start, held_end));
        }
    }
    let at = kept.iter().position(|(held, _)| lower(held, &start) == Ordering::Greater).unwrap_or(kept.len());
    kept.insert(at, (start, end));
    *ranges = kept;
}

impl Ranges {
    /// No range at all.
    #[must_use]
    pub fn new() -> Ranges {
        Ranges::default()
    }

    /// Whether it holds no range.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.trees.is_empty() && self.catalog.is_empty()
    }

    /// A range of the keys of `tree`.
    pub fn range(&mut self, tree: &[u8], range: Range) {
        if holds_any(&range) {
            add(self.trees.entry(tree.to_vec()).or_default(), range);
        }
    }

    /// One key of `tree`.
    pub fn key(&mut self, tree: &[u8], key: &[u8]) {
        self.range(tree, (Bound::Included(key.to_vec()), Bound::Included(key.to_vec())));
    }

    /// Every key of `tree`.
    pub fn tree(&mut self, tree: &[u8]) {
        self.range(tree, ALL);
    }

    /// A range of the names in the catalog.
    pub fn names(&mut self, range: Range) {
        add(&mut self.catalog, range);
    }

    /// One name in the catalog.
    pub fn name(&mut self, name: &[u8]) {
        self.names((Bound::Included(name.to_vec()), Bound::Included(name.to_vec())));
    }

    /// Every range of another, put into this. What it gives maintains only if this and `other` both did, so ranges of
    /// several commits are put together from the first commit's: from [`Ranges::new`], which did not, they never do.
    pub fn extend(&mut self, other: &Ranges) {
        // Ranges together maintain only if every one of them did: a watch of what an exact index answers may pass
        // them over only then.
        self.maintains &= other.maintains;
        for (tree, ranges) in &other.trees {
            ranges.iter().for_each(|range| self.range(tree, range.clone()));
        }
        other.catalog.iter().for_each(|range| self.names(range.clone()));
    }

    /// Whether any range of this shares a key, or a name, with any of `other`'s.
    #[must_use]
    pub fn meets(&self, other: &Ranges) -> bool {
        let any = |ones: &[Range], others: &[Range]| ones.iter().any(|one| others.iter().any(|o| meet(one, o)));
        any(&self.catalog, &other.catalog)
            || self.trees.iter().any(|(tree, ranges)| other.trees.get(tree).is_some_and(|others| any(ranges, others)))
    }

    /// The ranges of each tree, in order of the tree's name and then of where each begins.
    pub fn of_trees(&self) -> impl Iterator<Item = (&[u8], &[Range])> {
        self.trees.iter().map(|(tree, ranges)| (tree.as_slice(), ranges.as_slice()))
    }

    /// The ranges of names in the catalog, in order of where each begins.
    #[must_use]
    pub fn of_catalog(&self) -> &[Range] {
        &self.catalog
    }

    /// Whether the commit these are of said it changes how what it wrote is stored and not what it means: a fold or a
    /// merge of an index ([`crate::tree::Db::maintains`]). What it changed is still every range here, and a watch of
    /// what an index answers may pass it over; one of how the index is stored may not. Never of a read.
    #[must_use]
    pub fn maintains(&self) -> bool {
        self.maintains
    }
}

/// What a commit that did `done` says it changed.
#[must_use]
pub fn dirty(done: &[Done]) -> Ranges {
    let mut ranges = Ranges::new();
    for done in done {
        match done {
            Done::Put { tree, key, .. }
            | Done::Link { tree, key, .. }
            | Done::Append { tree, key, .. }
            | Done::Delete { tree, key } => {
                ranges.key(tree, key);
            }
            Done::DeleteRange { tree, range } => ranges.range(tree, range.clone()),
            // A tree made held nothing before, and a read of it then recorded its name: the name is enough, and what
            // is put into it is told by its keys (the model of tracked reads, `tracked.rs`).
            Done::Create { tree, .. } => ranges.name(tree),
            // A tree planted holds keys no operation names, where a read found no tree.
            Done::Drop { tree } | Done::Plant { tree, .. } => {
                ranges.tree(tree);
                ranges.name(tree);
            }
            Done::Rename { from, to } => {
                ranges.tree(from);
                ranges.tree(to);
                ranges.name(from);
                ranges.name(to);
            }
            Done::Swap { one, other } => {
                ranges.tree(one);
                ranges.tree(other);
                // Each name has the other's tree now, its layout with it.
                ranges.name(one);
                ranges.name(other);
            }
            Done::Ended { epoch, .. } => ranges.key(EPOCHS, &epoch.to_be_bytes()),
            Done::Maintains => ranges.maintains = true,
        }
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    fn included(start: &[u8], end: &[u8]) -> Range {
        (Bound::Included(start.to_vec()), Bound::Included(end.to_vec()))
    }

    #[test]
    fn ranges_meet_when_they_share_a_key_and_not_otherwise() {
        let meets = |one: Range, other: Range| {
            let (mut a, mut b) = (Ranges::new(), Ranges::new());
            a.range(b"t", one);
            b.range(b"t", other);
            a.meets(&b)
        };
        assert!(meets(included(b"a", b"c"), included(b"c", b"d")), "they share c");
        assert!(!meets((Bound::Included(b"a".to_vec()), Bound::Excluded(b"c".to_vec())), included(b"c", b"d")));
        assert!(!meets(included(b"a", b"b"), included(b"c", b"d")));
        assert!(meets(ALL, included(b"x", b"x")));
        // No key lies between `a` and `a` with a zero byte after it, and every other pair has some.
        assert!(!meets((Bound::Excluded(b"a".to_vec()), Bound::Excluded(b"a\0".to_vec())), ALL));
        assert!(meets((Bound::Excluded(b"a".to_vec()), Bound::Excluded(b"b".to_vec())), included(b"a\0", b"a\0")));
        // Another tree, or the catalog, is never met by a tree's keys.
        let (mut a, mut b) = (Ranges::new(), Ranges::new());
        a.key(b"t", b"k");
        b.key(b"u", b"k");
        b.name(b"k");
        assert!(!a.meets(&b));
    }

    /// Two ranges either side of a key they both leave out are two, and do not hold it; a range strictly between a
    /// key and itself holds nothing; between a key and that key with two zero bytes after it lies the one with one.
    #[test]
    fn the_edges_of_ranges_are_exact() {
        let mut either_side = Ranges::new();
        either_side.range(b"t", (Bound::Unbounded, Bound::Excluded(b"m".to_vec())));
        either_side.range(b"t", (Bound::Excluded(b"m".to_vec()), Bound::Unbounded));
        let mut m = Ranges::new();
        m.key(b"t", b"m");
        assert!(!either_side.meets(&m), "{either_side:?}");
        // Two with keys between them are two, and do not hold those keys.
        let mut apart = Ranges::new();
        apart.range(b"t", (Bound::Unbounded, Bound::Excluded(b"c".to_vec())));
        apart.range(b"t", (Bound::Excluded(b"e".to_vec()), Bound::Unbounded));
        let mut d = Ranges::new();
        d.key(b"t", b"d");
        assert!(!apart.meets(&d), "{apart:?}");
        let mut nothing = Ranges::new();
        nothing.range(b"t", (Bound::Excluded(b"m".to_vec()), Bound::Excluded(b"m".to_vec())));
        assert!(nothing.is_empty());
        let mut between = Ranges::new();
        between.range(b"t", (Bound::Excluded(b"a".to_vec()), Bound::Excluded(b"a\0\0".to_vec())));
        let mut one = Ranges::new();
        one.key(b"t", b"a\0");
        assert!(between.meets(&one));
    }

    /// Ranges together say they maintain only if both did; and none, which says it does not, says so of any it is
    /// given.
    #[test]
    fn ranges_together_maintain_only_if_every_one_did() {
        let of = |maintains: bool| Ranges { maintains, ..Ranges::new() };
        for (one, other) in [(true, true), (true, false), (false, true), (false, false)] {
            let mut ranges = of(one);
            ranges.extend(&of(other));
            assert_eq!(ranges.maintains(), one && other, "{one} with {other}");
        }
        let mut none = Ranges::new();
        none.extend(&of(true));
        assert!(!none.maintains(), "it errs the safe way");
    }

    #[test]
    fn ranges_are_put_together_and_read_back() {
        let mut ranges = Ranges::new();
        assert!(ranges.is_empty());
        ranges.name(b"n");
        assert!(!ranges.is_empty(), "a name is a range");
        let mut more = Ranges::new();
        more.key(b"t", b"k");
        more.names((Bound::Included(b"a".to_vec()), Bound::Included(b"b".to_vec())));
        ranges.extend(&more);
        assert!(ranges.meets(&more));
        assert_eq!(ranges.of_catalog(), &[included(b"a", b"b"), included(b"n", b"n")]);
        assert_eq!(ranges.of_trees().collect::<Vec<_>>(), alloc::vec![(&b"t"[..], &[included(b"k", b"k")][..])]);
        let mut keys = Ranges::new();
        keys.key(b"u", b"k");
        assert!(!keys.is_empty());
    }

    #[test]
    fn ranges_that_meet_or_touch_are_kept_as_one() {
        let mut ranges = Ranges::new();
        ranges.range(b"t", (Bound::Included(b"a".to_vec()), Bound::Excluded(b"c".to_vec())));
        ranges.range(b"t", included(b"c", b"e"));
        ranges.range(b"t", included(b"x", b"y"));
        ranges.range(b"t", included(b"b", b"d"));
        let (_, kept) = ranges.of_trees().next().expect("one tree");
        assert_eq!(kept, &[included(b"a", b"e"), included(b"x", b"y")]);
        // A range that holds nothing is not kept.
        ranges.range(b"u", (Bound::Excluded(b"b".to_vec()), Bound::Included(b"a".to_vec())));
        assert_eq!(ranges.of_trees().count(), 1);
    }

    #[test]
    fn a_commit_says_it_changed_what_it_did() {
        let done = [
            Done::Put { tree: b"t".to_vec(), key: b"k".to_vec(), value: b"v".to_vec() },
            Done::Rename { from: b"a".to_vec(), to: b"b".to_vec() },
            Done::Swap { one: b"c".to_vec(), other: b"d".to_vec() },
        ];
        let changed = dirty(&done);
        let mut asked = Ranges::new();
        asked.key(b"t", b"k");
        assert!(changed.meets(&asked));
        for tree in [b"a", b"b", b"c", b"d"] {
            let mut asked = Ranges::new();
            asked.key(tree, b"anything");
            assert!(changed.meets(&asked), "{tree:?}");
        }
        let mut names = Ranges::new();
        names.name(b"a");
        assert!(changed.meets(&names), "a rename changes the names in the catalog");
        let mut swapped = Ranges::new();
        swapped.name(b"c");
        assert!(changed.meets(&swapped), "a swap changes both names' trees and layouts");
    }

    /// A tree dropped is told whole, and by its name: its keys went, whichever they were.
    #[test]
    fn a_tree_dropped_is_told_whole_and_by_its_name() {
        let changed = dirty(&[Done::Drop { tree: b"t".to_vec() }]);
        let (mut name, mut key) = (Ranges::new(), Ranges::new());
        name.name(b"t");
        key.key(b"t", b"any");
        assert!(changed.meets(&name) && changed.meets(&key));
    }

    /// A tree made, and what was put into it, is told by its name and the keys put: a consumer of it learns which
    /// keys are new, and a read of it before it was there recorded its name.
    #[test]
    fn a_tree_made_is_told_by_its_name_and_its_keys() {
        let done = [
            Done::Create { tree: b"t".to_vec(), layout: crate::tree::Layout::default() },
            Done::Put { tree: b"t".to_vec(), key: b"a".to_vec(), value: b"1".to_vec() },
        ];
        let changed = dirty(&done);
        let (mut name, mut put, mut other) = (Ranges::new(), Ranges::new(), Ranges::new());
        name.name(b"t");
        put.key(b"t", b"a");
        other.key(b"t", b"b");
        assert!(changed.meets(&name) && changed.meets(&put));
        assert!(!changed.meets(&other), "a key not put into it is not said to have changed");
    }
}
