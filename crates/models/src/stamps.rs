//! What a stamp covers: `changed_since(range, S)` over a tree whose leaves are removed, whose subtrees are cut out
//! and whose root is replaced.
//!
//! The model is a small copy-on-write B+tree as `docs/design.md` describes its stamps (The kernel: file, pages and
//! trees). A page carries the sequence number of the commit that wrote it. A branch entry carries its child's stamp
//! and an interval stamp, which moves whenever the range of keys the entry covers changes. The catalog entry
//! carries the root's stamp and the commit that last swapped the root for a page that commit did not write.
//!
//! `changed_since` prunes a subtree whose stamp is not newer than `S`. That alone is unsound, and the two extra
//! stamps are why: when a leaf is emptied and removed, or a range delete cuts whole subtrees out, a neighbouring
//! entry comes to cover their keys without its own page being rewritten; and when a tree is replaced by one built
//! earlier, or a root with one child left gives way to that child, the new root's page is older than the change.
//!
//! The claim is one-sided: where `changed_since` says no, the range holds what it held at `S`. It may say yes for
//! a range that did not change (a leaf is one unit, and an entry whose interval moved is one unit), which costs a
//! re-run and nothing else.
//!
//! What the model leaves out: values (a key is there or not), merging two half-empty leaves (the leaf that takes
//! the keys is rewritten, so its own stamp covers it), and more than one named tree.

use crate::explore::{Parted, Whole};

/// The stamps `changed_since` reads beyond a page's own. [`Protocol::DESIGN`] is both.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A branch entry's interval stamp moves when the keys it covers change, and `changed_since` reads it.
    pub interval_stamps: bool,
    /// The catalog records the commit that last made the root a page that commit did not write, and
    /// `changed_since` reads it.
    pub root_swap_stamped: bool,
}

impl Protocol {
    /// Both.
    pub const DESIGN: Protocol = Protocol { interval_stamps: true, root_swap_stamped: true };
}

/// A tree over a few keys, and how much may happen to it.
#[derive(Clone, Copy, Debug)]
pub struct Stamped {
    /// The stamps in force.
    pub protocol: Protocol,
    /// Keys are `0..keys`: at most 8.
    pub keys: u8,
    /// The most keys a leaf holds, and the most entries a branch holds.
    pub fanout: usize,
    /// Commits made in the run.
    pub commits: u8,
    /// Whether trees are built aside and swapped in.
    pub swaps: bool,
}

/// A set of keys, a bit each.
type Keys = u8;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Node {
    Leaf { stamp: u8, keys: Keys },
    Branch { stamp: u8, entries: Vec<Entry> },
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Entry {
    /// The entry covers from this key up to the next entry's, or to the end of its branch.
    low: u8,
    child_stamp: u8,
    interval_stamp: u8,
    child: Node,
}

impl Node {
    fn stamp(&self) -> u8 {
        match self {
            Node::Leaf { stamp, .. } | Node::Branch { stamp, .. } => *stamp,
        }
    }

    fn keys(&self) -> Keys {
        match self {
            Node::Leaf { keys, .. } => *keys,
            Node::Branch { entries, .. } => entries.iter().fold(0, |keys, entry| keys | entry.child.keys()),
        }
    }

    fn is_empty(&self) -> bool {
        match self {
            Node::Leaf { keys, .. } => *keys == 0,
            Node::Branch { entries, .. } => entries.is_empty(),
        }
    }

    fn depth(&self) -> usize {
        match self {
            Node::Leaf { .. } => 1,
            Node::Branch { entries, .. } => 1 + entries.iter().map(|entry| entry.child.depth()).max().unwrap_or(0),
        }
    }
}

/// The keys of `[from, to)`.
fn range(from: u8, to: u8) -> Keys {
    (0..8).filter(|key| (from..to).contains(key)).fold(0, |keys, key| keys | 1 << key)
}

/// The range each entry of a branch covering `[low, high)` covers.
fn intervals(entries: &[Entry], low: u8, high: u8) -> Vec<(u8, u8)> {
    (0..entries.len())
        .map(|at| {
            let from = if at == 0 { low } else { entries[at].low };
            (from, entries.get(at + 1).map_or(high, |next| next.low))
        })
        .collect()
}

/// One thing that can happen: each is a commit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// Write a key that is not there.
    Put(u8),
    /// Delete a key that is there.
    Delete(u8),
    /// Delete every key of `[from, to)`, cutting out whole the subtrees that lie inside it.
    DeleteRange {
        /// The first key deleted.
        from: u8,
        /// The key after the last.
        to: u8,
    },
    /// Build a tree of these keys aside, as a bulk load does.
    Stage(u8),
    /// Make the tree built aside the tree, in one commit.
    Swap,
}

/// What the system holds: the tree, its catalog entry, and a tree being built aside.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The commit that made this tree.
    seq: u8,
    root: Node,
    /// The commit that last made the root a page it did not write.
    swapped: u8,
    staged: Option<Node>,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Ghost {
    /// The keys the tree held after each commit: what a snapshot at that commit reads.
    history: Vec<Keys>,
    /// What has happened to the tree, for the checks that it did.
    seen: Seen,
}

/// How much of what [`Stamped`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// What a commit did to the tree's shape, or what all of them have.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    split: bool,
    absorbed: bool,
    cut: bool,
    collapsed: bool,
    swapped: bool,
}

impl Seen {
    fn and(self, more: Seen) -> Seen {
        Seen {
            split: self.split || more.split,
            absorbed: self.absorbed || more.absorbed,
            cut: self.cut || more.cut,
            collapsed: self.collapsed || more.collapsed,
            swapped: self.swapped || more.swapped,
        }
    }
}

impl Stamped {
    /// Leaves of `keys` at full fill under as many levels of branches as they need, every page stamped `seq`.
    fn bulk(&self, keys: Keys, seq: u8) -> Node {
        let all: Vec<u8> = (0..self.keys).filter(|key| keys & (1 << key) != 0).collect();
        let mut level: Vec<(u8, Node)> = all
            .chunks(self.fanout)
            .map(|chunk| (chunk[0], Node::Leaf { stamp: seq, keys: chunk.iter().fold(0, |keys, key| keys | 1 << key) }))
            .collect();
        if level.is_empty() {
            return Node::Leaf { stamp: seq, keys: 0 };
        }
        while level.len() > 1 {
            level = level
                .chunks(self.fanout)
                .map(|chunk| {
                    let entries = chunk.iter().cloned().map(|(low, child)| Entry {
                        low,
                        child_stamp: seq,
                        interval_stamp: seq,
                        child,
                    });
                    (chunk[0].0, Node::Branch { stamp: seq, entries: entries.collect() })
                })
                .collect();
        }
        level.remove(0).1
    }

    /// Write `key` under `node`. A node that overflows gives back its upper half and the key it starts at.
    fn put(&self, node: &mut Node, key: u8, seq: u8, seen: &mut Seen) -> Option<(u8, Node)> {
        match node {
            Node::Leaf { stamp, keys } => {
                (*stamp, *keys) = (seq, *keys | 1 << key);
                let held: Vec<u8> = (0..8).filter(|key| *keys & (1 << key) != 0).collect();
                (held.len() > self.fanout).then(|| {
                    let upper = &held[held.len() / 2..];
                    let moved = upper.iter().fold(0, |keys, key| keys | 1 << key);
                    *keys &= !moved;
                    seen.split = true;
                    (upper[0], Node::Leaf { stamp: seq, keys: moved })
                })
            }
            Node::Branch { stamp, entries } => {
                *stamp = seq;
                let at = entries.iter().rposition(|entry| entry.low <= key).unwrap_or(0);
                let overflow = self.put(&mut entries[at].child, key, seq, seen);
                entries[at].child_stamp = seq;
                if let Some((low, child)) = overflow {
                    // The entry that was split covers less, and the new one covers what it gave up.
                    entries[at].interval_stamp = seq;
                    entries.insert(at + 1, Entry { low, child_stamp: seq, interval_stamp: seq, child });
                }
                (entries.len() > self.fanout).then(|| {
                    let upper = entries.split_off(entries.len() / 2);
                    (upper[0].low, Node::Branch { stamp: seq, entries: upper })
                })
            }
        }
    }

    /// Delete the keys of `[from, to)` under `node`, which covers `[low, high)`. Whether anything was deleted.
    fn delete(&self, node: &mut Node, (low, high): (u8, u8), (from, to): (u8, u8), seq: u8, seen: &mut Seen) -> bool {
        match node {
            Node::Leaf { stamp, keys } => {
                let gone = *keys & range(from, to);
                if gone != 0 {
                    (*stamp, *keys) = (seq, *keys & !gone);
                }
                gone != 0
            }
            Node::Branch { stamp, entries } => {
                let before = intervals(entries, low, high);
                let mut kept = Vec::new();
                let mut changed = false;
                for (mut entry, covers) in std::mem::take(entries).into_iter().zip(&before) {
                    if from <= covers.0 && covers.1 <= to {
                        // Wholly inside: cut out, its pages not read.
                        (changed, seen.cut) = (true, true);
                        continue;
                    }
                    if covers.0 < to && from < covers.1 && self.delete(&mut entry.child, *covers, (from, to), seq, seen)
                    {
                        changed = true;
                        entry.child_stamp = seq;
                        if entry.child.is_empty() {
                            continue;
                        }
                    }
                    kept.push((entry, *covers));
                }
                if changed {
                    *stamp = seq;
                    let (mut entries_kept, was): (Vec<Entry>, Vec<(u8, u8)>) = kept.into_iter().unzip();
                    if let Some(first) = entries_kept.first_mut() {
                        first.low = low;
                    }
                    let now = intervals(&entries_kept, low, high);
                    for ((entry, was), now) in entries_kept.iter_mut().zip(&was).zip(&now) {
                        if was != now {
                            // It covers keys another entry covered, and its own page was not rewritten for it.
                            entry.interval_stamp = seq;
                            seen.absorbed |= entry.child_stamp != seq;
                        }
                    }
                    *entries = entries_kept;
                } else {
                    *entries = kept.into_iter().map(|(entry, _)| entry).collect();
                }
                changed
            }
        }
    }

    /// Whether `[from, to)` may hold something other than it held at commit `since`.
    pub fn changed_since(&self, system: &System, (from, to): (u8, u8), since: u8) -> bool {
        if self.protocol.root_swap_stamped && system.swapped > since {
            return true;
        }
        system.root.stamp() > since && self.walk(&system.root, (0, self.keys), (from, to), since)
    }

    /// The same of a node whose stamp is newer than `since`.
    fn walk(&self, node: &Node, (low, high): (u8, u8), (from, to): (u8, u8), since: u8) -> bool {
        match node {
            // A leaf is one unit: any of its keys may be the one that changed.
            Node::Leaf { .. } => true,
            Node::Branch { entries, .. } => entries.iter().zip(intervals(entries, low, high)).any(|(entry, covers)| {
                let overlaps = covers.0 < to && from < covers.1;
                let moved = self.protocol.interval_stamps && entry.interval_stamp > since;
                overlaps && (moved || (entry.child_stamp > since && self.walk(&entry.child, covers, (from, to), since)))
            }),
        }
    }

    /// Every range of keys.
    fn ranges(&self) -> impl Iterator<Item = (u8, u8)> {
        let keys = self.keys;
        (0..keys).flat_map(move |from| (from + 1..=keys).map(move |to| (from, to)))
    }

    /// The trees a bulk load may build aside: none, the lower half, and all but the first key.
    fn staged_sets(&self) -> [Keys; 3] {
        [0, range(0, self.keys / 2), range(1, self.keys)]
    }
}

impl Stamped {
    /// The tree after a commit, and what the commit did to its shape.
    fn commit(&self, system: &System, action: &Action) -> (System, Seen) {
        let mut system = system.clone();
        system.seq += 1;
        let (seq, mut seen) = (system.seq, Seen::default());
        let whole = (0, self.keys);
        match *action {
            Action::Put(key) => {
                if let Some((low, child)) = self.put(&mut system.root, key, seq, &mut seen) {
                    let lower = std::mem::replace(&mut system.root, Node::Leaf { stamp: seq, keys: 0 });
                    let entry = |low, child| Entry { low, child_stamp: seq, interval_stamp: seq, child };
                    system.root = Node::Branch { stamp: seq, entries: vec![entry(0, lower), entry(low, child)] };
                }
            }
            Action::Delete(key) => {
                self.delete(&mut system.root, whole, (key, key + 1), seq, &mut seen);
            }
            Action::DeleteRange { from, to } => {
                self.delete(&mut system.root, whole, (from, to), seq, &mut seen);
            }
            Action::Stage(set) => system.staged = Some(self.bulk(self.staged_sets()[usize::from(set)], seq)),
            Action::Swap => {
                system.root = system.staged.take().expect("a tree was built aside");
                system.swapped = seq;
                seen.swapped = true;
            }
        }
        // A root left with one child gives way to it, and that child's page is older than this commit.
        loop {
            match &mut system.root {
                Node::Branch { entries, .. } if entries.len() == 1 => {
                    system.root = entries.remove(0).child;
                    system.swapped = seq;
                    seen.collapsed = true;
                }
                Node::Branch { entries, .. } if entries.is_empty() => system.root = Node::Leaf { stamp: seq, keys: 0 },
                _ => break,
            }
        }
        (system, seen)
    }
}

impl Parted for Stamped {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System { seq: 0, root: Node::Leaf { stamp: 0, keys: 0 }, swapped: 0, staged: None };
        let ghost = Ghost { history: vec![0], seen: Seen::default() };
        vec![Whole { system, ghost, spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if spent.commits == self.commits {
            return actions;
        }
        let held = system.root.keys();
        for key in 0..self.keys {
            actions.push(if held & (1 << key) == 0 { Action::Put(key) } else { Action::Delete(key) });
        }
        for (from, to) in self.ranges() {
            // A range of one key is a delete, and a range holding nothing writes nothing.
            if to - from > 1 && held & range(from, to) != 0 {
                actions.push(Action::DeleteRange { from, to });
            }
        }
        if self.swaps {
            match system.staged {
                None => actions.extend((0..3).map(Action::Stage)),
                Some(_) => actions.push(Action::Swap),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        self.commit(system, action).0
    }

    /// The commit is made again from the tree as it was, for what it did to the tree's shape: a step says what
    /// the tree is, and not how it came to be.
    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let (_, did) = self.commit(before, action);
        let mut history = ghost.history.clone();
        history.push(after.root.keys());
        Ghost { history, seen: ghost.seen.and(did) }
    }

    fn spend(&self, spent: &Spent, _: &Action) -> Spent {
        Spent { commits: spent.commits + 1 }
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Node, Stamped, State, range};

    /// Where `changed_since(range, S)` says no, the range holds what it held at `S`: for every range and every `S`.
    pub fn a_stamp_never_hides_a_change(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            let now = state.system.root.keys();
            (0..=state.system.seq).all(|since| {
                let then = state.ghost.history[usize::from(since)];
                model.ranges().all(|(from, to)| {
                    model.changed_since(&state.system, (from, to), since) || (now ^ then) & range(from, to) == 0
                })
            })
        }
    }

    /// Nothing has changed since the newest commit, and `changed_since` says so of every range.
    pub fn nothing_has_changed_since_now(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| model.ranges().all(|range| !model.changed_since(&state.system, range, state.system.seq))
    }

    /// The tree is consistent with itself: an entry holds its child's stamp, no node but the root is empty, and
    /// every key is under the entry that covers it.
    pub fn the_tree_is_well_formed(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        fn well_formed(node: &Node, (low, high): (u8, u8), fanout: usize) -> bool {
            match node {
                Node::Leaf { keys, .. } => *keys & !range(low, high) == 0 && keys.count_ones() as usize <= fanout,
                Node::Branch { entries, .. } => {
                    entries.len() <= fanout
                        && entries.iter().zip(super::intervals(entries, low, high)).all(|(entry, covers)| {
                            entry.child_stamp == entry.child.stamp()
                                && !entry.child.is_empty()
                                && covers.0 < covers.1
                                && well_formed(&entry.child, covers, fanout)
                        })
                }
            }
        }
        move |state| well_formed(&state.system.root, (0, model.keys), model.fanout)
    }

    /// `changed_since` says no of one range while it says yes of another: it prunes, and is not saying yes to all.
    pub fn a_range_is_pruned(model: &Stamped) -> impl Fn(&State) -> bool + '_ {
        move |state| {
            (0..state.system.seq).any(|since| {
                model.changed_since(&state.system, (0, model.keys), since)
                    && model.ranges().any(|range| !model.changed_since(&state.system, range, since))
            })
        }
    }

    /// A leaf overflowed and was split.
    pub fn a_leaf_splits(state: &State) -> bool {
        state.ghost.seen.split
    }

    /// An entry came to cover keys another entry covered, without its own page being rewritten.
    pub fn an_entry_absorbs_a_removed_neighbour(state: &State) -> bool {
        state.ghost.seen.absorbed
    }

    /// A range delete cut a subtree out whole.
    pub fn a_subtree_is_cut_out(state: &State) -> bool {
        state.ghost.seen.cut
    }

    /// A root with one child left gave way to it.
    pub fn a_root_collapses(state: &State) -> bool {
        state.ghost.seen.collapsed
    }

    /// A tree built aside was swapped in.
    pub fn a_tree_is_swapped_in(state: &State) -> bool {
        state.ghost.seen.swapped
    }

    /// The tree is three pages deep.
    pub fn the_tree_has_three_levels(state: &State) -> bool {
        state.system.root.depth() >= 3
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Protocol, Stamped};
    use crate::explore::{Check, Finding};

    fn check(model: &Stamped) -> Check<'_, Stamped> {
        Check::new(model)
            .may_end(|_| true)
            .limit(6_000_000)
            .always("a stamp never hides a change", holds::a_stamp_never_hides_a_change(model))
            .always("nothing has changed since now", holds::nothing_has_changed_since_now(model))
            .always("the tree is well formed", holds::the_tree_is_well_formed(model))
    }

    /// Whether the run broke the claim, and in how many steps.
    fn hides_a_change(model: &Stamped) -> bool {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property: "a stamp never hides a change", trace } => {
                eprintln!("stamps: broken: a stamp never hides a change, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("stamps:   {action:?}");
                }
                true
            }
            _ => panic!("{report}"),
        }
    }

    const TREE: Stamped = Stamped { protocol: Protocol::DESIGN, keys: 6, fanout: 2, commits: 4, swaps: false };

    // holds: stamp.covers-change
    #[test]
    fn a_stamp_never_hides_a_change_under_removal_and_range_delete() {
        let model = Stamped { keys: 6, commits: 6, ..TREE };
        let report = check(&model)
            .sometimes("a range is pruned", holds::a_range_is_pruned(&model))
            .sometimes("a leaf splits", holds::a_leaf_splits)
            .sometimes("an entry absorbs a removed neighbour", holds::an_entry_absorbs_a_removed_neighbour)
            .sometimes("a subtree is cut out", holds::a_subtree_is_cut_out)
            .sometimes("a root collapses", holds::a_root_collapses)
            .sometimes("the tree has three levels", holds::the_tree_has_three_levels)
            .run();
        report.assert_holds();
        eprintln!("stamps: removal and range delete: {} states, depth {}", report.states, report.depth);
    }

    // holds: stamp.covers-change
    #[test]
    fn a_stamp_never_hides_a_change_under_a_root_swap() {
        let model = Stamped { keys: 4, commits: 5, swaps: true, ..TREE };
        let report = check(&model)
            .sometimes("a range is pruned", holds::a_range_is_pruned(&model))
            .sometimes("a tree is swapped in", holds::a_tree_is_swapped_in)
            .sometimes("a root collapses", holds::a_root_collapses)
            .sometimes("an entry absorbs a removed neighbour", holds::an_entry_absorbs_a_removed_neighbour)
            .run();
        report.assert_holds();
        eprintln!("stamps: root swap: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn without_interval_stamps_a_removed_leaf_hides_its_deletes() {
        let protocol = Protocol { interval_stamps: false, ..Protocol::DESIGN };
        // A root of two entries collapses when one goes, which the swap stamp covers: the entry that absorbs a
        // neighbour without being rewritten sits a level down, in a tree three pages deep.
        assert!(hides_a_change(&Stamped { protocol, keys: 5, commits: 6, ..TREE }));
    }

    #[test]
    fn without_the_root_swap_stamp_a_swapped_in_tree_hides_everything() {
        let protocol = Protocol { root_swap_stamped: false, ..Protocol::DESIGN };
        assert!(hides_a_change(&Stamped { protocol, keys: 4, swaps: true, ..TREE }));
    }

    #[test]
    fn without_the_root_swap_stamp_a_collapsed_root_hides_what_was_beside_it() {
        let protocol = Protocol { root_swap_stamped: false, ..Protocol::DESIGN };
        assert!(hides_a_change(&Stamped { protocol, keys: 4, ..TREE }));
    }
}
