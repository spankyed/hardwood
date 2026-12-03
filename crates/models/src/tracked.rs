//! What a tracked read records, and what a commit says it changed: that a read whose answer a commit changes
//! recorded a range the commit says it changed.
//!
//! A tracked read records every range it touches (`docs/design.md`, Change detection), and a commit's record lists
//! what it changed: its dirty ranges. A watch is a read's ranges and its snapshot, and it is stale when a commit
//! after the snapshot has a dirty range that meets one of them. That is sound only if a commit that changes what
//! the read would answer always has such a range, and the claim is that it does whatever the read and the commit
//! are: proven once of what the tree records, not once of each query that reads it.
//!
//! The model is a database of a few named trees over a few keys, each key holding one of a few values or nothing,
//! and a tree being there or not. A read is made of the tree's own calls, each recording a range as it answers:
//!
//! - a get of one key;
//! - a seek from a key, forward or back, to the first key there: a scan is a seek and then seeks from just past
//!   each key it read, so a scan that stops early has read and recorded only what it went through;
//! - a summary of a range: how many keys and the sum of their values, as a count and a sum are kept;
//! - a listing of the trees there are, which is a read of the catalog's names and of no tree's keys.
//!
//! Each call may be any of them with any argument, so every read a caller can write is a run of the model: one
//! that chooses its next call from what the last answered asks one of these. Then commits are made, each any one
//! commit the database allows, and every call is asked again of the database the commits leave.
//!
//! What it leaves out: that keys are byte strings, so that between two keys there are always more (here a seek's
//! gap holds the keys between, which is what it has to hold); how ranges are merged as they accumulate (here a set
//! of keys a tree), which is the code's, held by the simulation at stage 3; and a tree's pages, since what a call
//! records is said of the keys it answers about and not of where they are.

use crate::explore::{Parted, Whole};

/// The rules of what is recorded and what is said changed. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A get records its key whether the key is there or not.
    pub gets_record_a_missing_key: bool,
    /// A seek records the keys it passed over, from where it began to the key it found, and not only that key.
    pub seeks_record_the_gap: bool,
    /// A seek that finds nothing records everything to the end of the tree from where it began.
    pub seeks_record_the_end: bool,
    /// A summary records its whole range, and not only the keys in it.
    pub summaries_record_their_range: bool,
    /// A range delete says its whole range changed, and not only the keys it took away.
    pub range_deletes_dirty_their_range: bool,
    /// Making a tree says the whole tree changed, and not only its name in the catalog and the keys put into it.
    /// Not a rule of the design: a read of a tree that is not there records its name, which a make dirties.
    pub makes_dirty_the_tree: bool,
    /// Dropping a tree says the whole tree changed.
    pub drops_dirty_the_tree: bool,
    /// Naming a tree again says both whole trees changed, the name it had and the one it has.
    pub renames_dirty_both_trees: bool,
    /// Swapping two trees says both whole trees changed.
    pub swaps_dirty_both_trees: bool,
    /// A listing of the trees records every name it covers in the catalog, there or not, and not only the names
    /// it found.
    pub listings_record_every_name: bool,
    /// Making, dropping or renaming a tree says its name changed in the catalog, both names for a rename.
    pub tree_changes_dirty_their_names: bool,
    /// Every read of a tree records the tree's name in the catalog, whatever keys it asks of: its answer is of the
    /// tree being there, even where it asks of no key.
    pub reads_record_their_tree: bool,
}

impl Protocol {
    /// Every rule the design has.
    pub const DESIGN: Protocol = Protocol {
        gets_record_a_missing_key: true,
        seeks_record_the_gap: true,
        seeks_record_the_end: true,
        summaries_record_their_range: true,
        range_deletes_dirty_their_range: true,
        makes_dirty_the_tree: false,
        drops_dirty_the_tree: true,
        renames_dirty_both_trees: true,
        swaps_dirty_both_trees: true,
        listings_record_every_name: true,
        tree_changes_dirty_their_names: true,
        reads_record_their_tree: true,
    };

    /// What `docs/design.md` said before this model: the full range of a range delete, a drop or a root swap, and
    /// of nothing else, and nothing of the catalog's names.
    pub const AS_IT_WAS: Protocol = Protocol {
        makes_dirty_the_tree: false,
        renames_dirty_both_trees: false,
        tree_changes_dirty_their_names: false,
        ..Protocol::DESIGN
    };
}

/// The most trees, and the most keys a tree.
const TREES: usize = 2;
const KEYS: usize = 4;

/// A database, and how much may happen to it.
#[derive(Clone, Copy, Debug)]
pub struct Tracked {
    /// The rules in force.
    pub protocol: Protocol,
    /// Trees are `0..trees`: at most 2.
    pub trees: u8,
    /// Keys are `1..=keys`: at most 4.
    pub keys: u8,
    /// Values are `1..=values`.
    pub values: u8,
    /// Calls made in the read.
    pub calls: u8,
    /// Commits made after it.
    pub commits: u8,
    /// Whether a commit may make, drop, rename or swap a tree, or only change the keys of trees that are there.
    pub trees_change: bool,
}

/// A tree: the value under each key, nothing being none. Key `k` is at `k - 1`.
type Tree = [u8; KEYS];

/// A set of places in a tree: a bit each, `0` before every key, `1..=keys` the keys, and `keys + 1` after every
/// key. A gap is recorded as every place in it, so an end is recorded as its place too.
type Places = u16;

/// One of a tree's calls.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Call {
    /// The value under a key.
    Get {
        /// Which tree.
        tree: u8,
        /// Which key.
        key: u8,
    },
    /// The first key there from a key on, forward or back, with its value.
    Seek {
        /// Which tree.
        tree: u8,
        /// Where it begins, the key itself included.
        from: u8,
        /// Toward greater keys, or toward lesser.
        forward: bool,
    },
    /// How many keys a range holds and the sum of their values.
    Summary {
        /// Which tree.
        tree: u8,
        /// Its least key.
        low: u8,
        /// Its greatest.
        high: u8,
    },
    /// Which trees there are.
    Trees,
}

/// What a call answered.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Answer {
    /// There is no tree of that name.
    NoTree,
    /// The value under the key, or none.
    Value(u8),
    /// The key found and its value, or nothing found.
    Found(Option<(u8, u8)>),
    /// How many keys, and the sum of their values.
    Summary(u8, u16),
    /// The trees there are, a bit each.
    Trees(u8),
}

/// One commit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Commit {
    /// Put a value under a key.
    Put {
        /// Which tree.
        tree: u8,
        /// Which key.
        key: u8,
        /// The value.
        value: u8,
    },
    /// Take a key away.
    Delete {
        /// Which tree.
        tree: u8,
        /// Which key.
        key: u8,
    },
    /// Take every key from `low` to `high` away.
    DeleteRange {
        /// Which tree.
        tree: u8,
        /// The least key of the range.
        low: u8,
        /// The greatest.
        high: u8,
    },
    /// Make a tree, holding nothing.
    Make(u8),
    /// Take a tree away.
    Drop(u8),
    /// Give a tree a name no tree has.
    Rename {
        /// The name it has.
        from: u8,
        /// The name it is to have.
        to: u8,
    },
    /// Give each of two trees what the other holds.
    Swap,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// The read makes a call, of the database as it was before any commit.
    Read(Call),
    /// A commit is made.
    Commit(Commit),
}

/// What the system holds: the database, what the read recorded and what the commits said they changed. The
/// two are what the kernel reports.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    trees: [Option<Tree>; TREES],
    recorded: [Places; TREES],
    dirty: [Places; TREES],
    /// The catalog's names a listing recorded, and those the commits said changed: a bit each.
    recorded_names: u8,
    dirty_names: u8,
}

/// What the checks keep: each call the read made, with what it answered.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Ghost {
    asked: Vec<(Call, Answer)>,
}

/// How much of what [`Tracked`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    calls: u8,
    commits: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

impl Tracked {
    /// The place after every key.
    fn end(&self) -> u8 {
        self.keys + 1
    }

    /// The places from `low` to `high`, both in.
    fn places(low: u8, high: u8) -> Places {
        (low..=high).fold(0, |places, at| places | 1 << at)
    }

    /// The keys `tree` holds, as places.
    fn held(&self, tree: &Tree) -> Places {
        (1..=self.keys).filter(|key| tree[usize::from(key - 1)] != 0).fold(0, |places, key| places | 1 << key)
    }

    /// The names there are, a bit each.
    fn names(trees: &[Option<Tree>; TREES]) -> u8 {
        (0..TREES).filter(|at| trees[*at].is_some()).fold(0, |names, at| names | 1 << at)
    }

    /// The names a listing records.
    fn listed(&self, trees: &[Option<Tree>; TREES]) -> u8 {
        if self.protocol.listings_record_every_name { (1 << self.trees) - 1 } else { Self::names(trees) }
    }

    /// What `call` answers of `trees`, and the places it records in the tree it reads. A listing reads no tree's
    /// keys: what it records is names ([`Tracked::listed`]).
    fn call(&self, trees: &[Option<Tree>; TREES], call: Call) -> (Answer, Places) {
        let rules = &self.protocol;
        match call {
            Call::Trees => (Answer::Trees(Self::names(trees)), 0),
            Call::Get { tree, key } => {
                let value = trees[usize::from(tree)].map_or(0, |held| held[usize::from(key - 1)]);
                let answer = if trees[usize::from(tree)].is_some() { Answer::Value(value) } else { Answer::NoTree };
                let records = value != 0 || rules.gets_record_a_missing_key;
                (answer, if records { 1 << key } else { 0 })
            }
            Call::Seek { tree, from, forward } => {
                let held = trees[usize::from(tree)];
                let found = held.and_then(|held| {
                    let mut on: Vec<u8> = (1..=self.keys).collect();
                    on.retain(|key| if forward { *key >= from } else { *key <= from });
                    if !forward {
                        on.reverse();
                    }
                    on.into_iter()
                        .find(|key| held[usize::from(key - 1)] != 0)
                        .map(|key| (key, held[usize::from(key - 1)]))
                });
                let answer = if held.is_some() { Answer::Found(found) } else { Answer::NoTree };
                let (low, high) = match (found, forward) {
                    (Some((key, _)), true) => (from, key),
                    (Some((key, _)), false) => (key, from),
                    (None, true) => (from, self.end()),
                    (None, false) => (0, from),
                };
                let places = match found {
                    Some((key, _)) if !rules.seeks_record_the_gap => 1 << key,
                    None if !rules.seeks_record_the_end => 0,
                    _ => Self::places(low, high),
                };
                (answer, places)
            }
            Call::Summary { tree, low, high } => {
                let Some(held) = trees[usize::from(tree)] else {
                    let places = if rules.summaries_record_their_range { Self::places(low, high) } else { 0 };
                    return (Answer::NoTree, places);
                };
                let in_range = (low..=high).filter(|key| held[usize::from(key - 1)] != 0);
                let count = u8::try_from(in_range.clone().count()).unwrap_or(u8::MAX);
                let sum = in_range.map(|key| u16::from(held[usize::from(key - 1)])).sum();
                let places = if rules.summaries_record_their_range {
                    Self::places(low, high)
                } else {
                    self.held(&held) & Self::places(low, high)
                };
                (Answer::Summary(count, sum), places)
            }
        }
    }

    /// Every call there is.
    fn calls(&self) -> impl Iterator<Item = Call> + '_ {
        (0..self.trees)
            .flat_map(move |tree| {
                let gets = (1..=self.keys).map(move |key| Call::Get { tree, key });
                let seeks = (1..=self.keys)
                    .flat_map(move |from| [true, false].map(|forward| Call::Seek { tree, from, forward }));
                let summaries = (1..=self.keys)
                    .flat_map(move |low| (low..=self.keys).map(move |high| Call::Summary { tree, low, high }));
                // A summary of no keys at all, which answers of the tree being there and of nothing else.
                let none = (self.keys >= 2).then_some(Call::Summary { tree, low: 2, high: 1 });
                gets.chain(seeks).chain(summaries).chain(none)
            })
            .chain([Call::Trees])
    }

    /// Every commit the database allows: a put or a delete to a tree that is there, a range delete that takes
    /// something away, a tree made where there is none, and a rename to a name no tree has.
    fn commits(&self, trees: &[Option<Tree>; TREES]) -> Vec<Commit> {
        let mut commits = Vec::new();
        for tree in 0..self.trees {
            let Some(held) = trees[usize::from(tree)] else {
                if self.trees_change {
                    commits.push(Commit::Make(tree));
                }
                continue;
            };
            for key in 1..=self.keys {
                for value in 1..=self.values {
                    if held[usize::from(key - 1)] != value {
                        commits.push(Commit::Put { tree, key, value });
                    }
                }
                if held[usize::from(key - 1)] != 0 {
                    commits.push(Commit::Delete { tree, key });
                }
            }
            for low in 1..=self.keys {
                for high in low + 1..=self.keys {
                    if self.held(&held) & Self::places(low, high) != 0 {
                        commits.push(Commit::DeleteRange { tree, low, high });
                    }
                }
            }
            if !self.trees_change {
                continue;
            }
            commits.push(Commit::Drop(tree));
            for to in 0..self.trees {
                if trees[usize::from(to)].is_none() {
                    commits.push(Commit::Rename { from: tree, to });
                }
            }
        }
        if self.trees_change && self.trees == 2 && trees.iter().all(Option::is_some) {
            commits.push(Commit::Swap);
        }
        commits
    }

    /// The names a commit says changed in the catalog.
    fn renamed(&self, commit: Commit) -> u8 {
        if !self.protocol.tree_changes_dirty_their_names {
            return 0;
        }
        match commit {
            Commit::Make(tree) | Commit::Drop(tree) => 1 << tree,
            Commit::Rename { from, to } => 1 << from | 1 << to,
            // A swap leaves the same names, each with what the other held.
            Commit::Swap | Commit::Put { .. } | Commit::Delete { .. } | Commit::DeleteRange { .. } => 0,
        }
    }

    /// The database a commit leaves, and the places of each tree it says it changed.
    fn commit(&self, trees: &[Option<Tree>; TREES], commit: Commit) -> ([Option<Tree>; TREES], [Places; TREES]) {
        let rules = &self.protocol;
        let whole = Self::places(0, self.end());
        let held = |tree: u8| trees[usize::from(tree)].map_or(0, |held| self.held(&held));
        let mut after = *trees;
        let mut dirty = [0; TREES];
        match commit {
            Commit::Put { tree, key, value } => {
                if let Some(held) = &mut after[usize::from(tree)] {
                    held[usize::from(key - 1)] = value;
                }
                dirty[usize::from(tree)] = 1 << key;
            }
            Commit::Delete { tree, key } => {
                if let Some(held) = &mut after[usize::from(tree)] {
                    held[usize::from(key - 1)] = 0;
                }
                dirty[usize::from(tree)] = 1 << key;
            }
            Commit::DeleteRange { tree, low, high } => {
                if let Some(held) = &mut after[usize::from(tree)] {
                    (low..=high).for_each(|key| held[usize::from(key - 1)] = 0);
                }
                let range = Self::places(low, high);
                dirty[usize::from(tree)] =
                    if rules.range_deletes_dirty_their_range { range } else { held(tree) & range };
            }
            Commit::Make(tree) => {
                after[usize::from(tree)] = Some([0; KEYS]);
                // A tree made holds nothing, so it wrote no key.
                dirty[usize::from(tree)] = if rules.makes_dirty_the_tree { whole } else { 0 };
            }
            Commit::Drop(tree) => {
                after[usize::from(tree)] = None;
                dirty[usize::from(tree)] = if rules.drops_dirty_the_tree { whole } else { held(tree) };
            }
            Commit::Rename { from, to } => {
                after[usize::from(to)] = after[usize::from(from)].take();
                let moved = if rules.renames_dirty_both_trees { whole } else { held(from) };
                dirty[usize::from(from)] = moved;
                dirty[usize::from(to)] = moved;
            }
            Commit::Swap => {
                after.swap(0, 1);
                let moved = if rules.swaps_dirty_both_trees { whole } else { held(0) | held(1) };
                dirty = [moved; TREES];
            }
        }
        (after, dirty)
    }

    /// Every database of `trees` trees over `keys` keys.
    fn databases(&self) -> Vec<[Option<Tree>; TREES]> {
        let mut trees: Vec<Option<Tree>> = vec![None];
        let mut tree = [0; KEYS];
        loop {
            trees.push(Some(tree));
            // The next tree, counting in base `values + 1` over the keys.
            let Some(at) = (0..usize::from(self.keys)).find(|at| tree[*at] < self.values) else { break };
            tree[at] += 1;
            tree[..at].fill(0);
        }
        let mut databases = vec![[None; TREES]];
        for at in 0..usize::from(self.trees) {
            databases = databases
                .into_iter()
                .flat_map(|database| {
                    trees.iter().map(move |tree| {
                        let mut database = database;
                        database[at] = *tree;
                        database
                    })
                })
                .collect();
        }
        databases
    }
}

impl Parted for Tracked {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        self.databases()
            .into_iter()
            .map(|trees| Whole {
                system: System { trees, recorded: [0; TREES], dirty: [0; TREES], recorded_names: 0, dirty_names: 0 },
                ghost: Ghost { asked: Vec::new() },
                spent: Spent::default(),
            })
            .collect()
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        // The read is of the database before the commits: it is a snapshot, and a call it makes after a commit
        // answers as one made before it.
        if spent.commits == 0 && spent.calls < self.calls {
            actions.extend(self.calls().map(Action::Read));
        }
        if spent.commits < self.commits {
            actions.extend(self.commits(&system.trees).into_iter().map(Action::Commit));
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut after = system.clone();
        match *action {
            Action::Read(call) => {
                let (_, places) = self.call(&system.trees, call);
                match call {
                    Call::Get { tree, .. } | Call::Seek { tree, .. } | Call::Summary { tree, .. } => {
                        after.recorded[usize::from(tree)] |= places;
                        if self.protocol.reads_record_their_tree {
                            after.recorded_names |= 1 << tree;
                        }
                    }
                    Call::Trees => after.recorded_names |= self.listed(&system.trees),
                }
            }
            Action::Commit(commit) => {
                let (trees, dirty) = self.commit(&system.trees, commit);
                after.trees = trees;
                after.dirty_names |= self.renamed(commit);
                for (all, more) in after.dirty.iter_mut().zip(dirty) {
                    *all |= more;
                }
            }
        }
        after
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, _: &System) -> Ghost {
        let mut ghost = ghost.clone();
        if let Action::Read(call) = *action {
            ghost.asked.push((call, self.call(&before.trees, call).0));
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        match action {
            Action::Read(_) => Spent { calls: spent.calls + 1, ..*spent },
            Action::Commit(_) => Spent { commits: spent.commits + 1, ..*spent },
        }
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{State, Tracked};

    /// Whether some call the read made answers otherwise now.
    fn an_answer_is_changed(model: &Tracked, state: &State) -> bool {
        state.ghost.asked.iter().any(|(call, answer)| model.call(&state.system.trees, *call).0 != *answer)
    }

    /// Whether a range the commits said they changed meets a range the read recorded, of a tree's keys or of the
    /// catalog's names.
    fn the_ranges_meet(state: &State) -> bool {
        let system = &state.system;
        system.recorded.iter().zip(system.dirty).any(|(recorded, dirty)| recorded & dirty != 0)
            || system.recorded_names & system.dirty_names != 0
    }

    /// If any call of the read answers otherwise after the commits, a range it recorded meets one they said they
    /// changed.
    pub fn a_changed_answer_meets_a_dirty_range(model: &Tracked) -> impl Fn(&State) -> bool + '_ {
        move |state| !an_answer_is_changed(model, state) || the_ranges_meet(state)
    }

    /// The commits change what the read answered.
    pub fn an_answer_is_changed_by_a_commit(model: &Tracked) -> impl Fn(&State) -> bool + '_ {
        move |state| an_answer_is_changed(model, state)
    }

    /// The commits changed something and the read is not stale: what a read recorded is not all there is.
    pub fn a_commit_leaves_a_read_alone(state: &State) -> bool {
        state.system.dirty.iter().any(|dirty| *dirty != 0)
            && state.system.recorded.iter().any(|recorded| *recorded != 0)
            && !the_ranges_meet(state)
    }

    /// A listing of the trees is left alone by a commit that changes a tree's keys.
    pub fn a_listing_is_left_alone_by_a_put(state: &State) -> bool {
        let system = &state.system;
        system.recorded_names != 0 && system.dirty.iter().any(|dirty| *dirty != 0) && !the_ranges_meet(state)
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol, Tracked, holds};
    use crate::explore::{Check, Finding};

    fn check(model: &Tracked) -> Check<'_, Tracked> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("a changed answer meets a dirty range", holds::a_changed_answer_meets_a_dirty_range(model))
    }

    fn holds_with_both_reached(model: &Tracked, what: &str) {
        let report = check(model)
            .sometimes("an answer is changed by a commit", holds::an_answer_is_changed_by_a_commit(model))
            .sometimes("a commit leaves a read alone", holds::a_commit_leaves_a_read_alone)
            .run();
        report.assert_holds();
        eprintln!("tracked: {what}: {} states, depth {}", report.states, report.depth);
    }

    /// Whether the run broke the claim, and in how many steps.
    fn misses_a_change(model: &Tracked) -> bool {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property: "a changed answer meets a dirty range", trace } => {
                eprintln!("tracked: broken: a changed answer meets a dirty range, in {} steps", trace.steps.len());
                eprintln!("tracked:   from {:?}", trace.start.system);
                for (action, _) in &trace.steps {
                    eprintln!("tracked:   {action:?}");
                }
                true
            }
            _ => panic!("{report}"),
        }
    }

    const ONE: Tracked =
        Tracked { protocol: Protocol::DESIGN, trees: 1, keys: 3, values: 2, calls: 1, commits: 1, trees_change: true };
    /// Trees that are there stay, and what changes is their keys.
    const KEYS_ONLY: Tracked = Tracked { trees_change: false, ..ONE };
    const TWO: Tracked = Tracked { trees: 2, keys: 2, ..ONE };

    // holds: tracked.misses-nothing
    #[test]
    fn a_read_of_several_calls_misses_no_commit_that_changes_it() {
        holds_with_both_reached(&Tracked { calls: 3, ..ONE }, "three calls, a commit");
    }

    // holds: tracked.misses-nothing
    #[test]
    fn a_read_misses_nothing_that_several_commits_change() {
        holds_with_both_reached(&Tracked { calls: 2, commits: 3, ..ONE }, "two calls, three commits");
    }

    // holds: tracked.misses-nothing
    #[test]
    fn a_read_misses_no_tree_made_dropped_renamed_or_swapped() {
        let model = Tracked { calls: 2, commits: 2, ..TWO };
        holds_with_both_reached(&model, "two trees, two calls, two commits");
        let report =
            check(&model).sometimes("a listing is left alone by a put", holds::a_listing_is_left_alone_by_a_put).run();
        report.assert_holds();
    }

    /// A summary of no keys of a tree not there, and the tree made: the answer changed, and it recorded no key.
    #[test]
    fn without_reads_recording_their_tree_a_read_of_no_keys_misses_the_tree_made() {
        let protocol = Protocol { reads_record_their_tree: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..ONE }));
    }

    #[test]
    fn without_every_name_recorded_a_listing_misses_a_tree_made_beside_what_it_found() {
        let protocol = Protocol { listings_record_every_name: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..TWO }));
    }

    #[test]
    fn without_tree_changes_dirtying_their_names_a_listing_misses_a_tree_made() {
        let protocol = Protocol { tree_changes_dirty_their_names: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..TWO }));
    }

    #[test]
    fn as_the_design_was_a_tree_made_where_a_read_found_none_is_missed() {
        assert!(misses_a_change(&Tracked { protocol: Protocol::AS_IT_WAS, ..ONE }));
    }

    /// With reads recording their tree's name, a rename meets a read by the name it dirties; without that, by the
    /// whole tree, which this rule is.
    #[test]
    fn without_renames_dirtying_both_trees_a_tree_renamed_into_a_name_read_is_missed() {
        let protocol = Protocol { renames_dirty_both_trees: false, reads_record_their_tree: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..TWO }));
    }

    /// As for a rename: the name covers a drop where reads record it, and the whole tree where they do not.
    #[test]
    fn without_drops_dirtying_the_tree_an_empty_tree_dropped_is_missed() {
        let protocol = Protocol { drops_dirty_the_tree: false, reads_record_their_tree: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..ONE }));
    }

    #[test]
    fn without_a_missing_key_recorded_a_get_misses_the_put_of_it() {
        let protocol = Protocol { gets_record_a_missing_key: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..KEYS_ONLY }));
    }

    #[test]
    fn without_the_gap_recorded_a_seek_misses_a_key_put_where_it_passed() {
        let protocol = Protocol { seeks_record_the_gap: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..KEYS_ONLY }));
    }

    #[test]
    fn without_the_end_recorded_a_seek_that_found_nothing_misses_a_key_put_past_it() {
        let protocol = Protocol { seeks_record_the_end: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..KEYS_ONLY }));
    }

    #[test]
    fn without_its_range_recorded_a_summary_misses_a_key_put_in_it() {
        let protocol = Protocol { summaries_record_their_range: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..KEYS_ONLY }));
    }

    /// A tree made is told by its name in the catalog, and what is put into it by the keys: a read of it before it
    /// was there recorded its name, whatever it asked. The whole tree is not needed, and told as the whole tree,
    /// its first commit would tell a consumer of it nothing of which keys are new (#137).
    #[test]
    fn a_tree_made_is_told_by_its_name_and_the_keys_put_into_it() {
        const { assert!(!Protocol::DESIGN.makes_dirty_the_tree) };
        holds_with_both_reached(&Tracked { calls: 2, commits: 2, ..TWO }, "a make told by its name");
        holds_with_both_reached(&Tracked { calls: 2, commits: 3, ..ONE }, "a make told by its name, then puts");
    }

    /// Without reads recording their tree, the whole of a tree made is not enough either: a read of no keys of it
    /// records nothing for the whole tree to meet.
    #[test]
    fn without_reads_recording_their_tree_the_whole_of_a_tree_made_misses_too() {
        let protocol = Protocol { makes_dirty_the_tree: true, reads_record_their_tree: false, ..Protocol::DESIGN };
        assert!(misses_a_change(&Tracked { protocol, ..ONE }));
    }

    /// The full range of a range delete and of a swap is what costs least to list, and is not what makes the
    /// claim hold: the keys they took away or moved are enough, since every tree they touch is there before and
    /// after. A record that listed those keys would be as long as the trees.
    #[test]
    fn the_keys_a_range_delete_or_a_swap_moves_are_enough_for_the_claim() {
        let protocol =
            Protocol { range_deletes_dirty_their_range: false, swaps_dirty_both_trees: false, ..Protocol::DESIGN };
        holds_with_both_reached(&Tracked { protocol, calls: 2, commits: 2, ..TWO }, "keys alone");
    }
}
