//! What a commit says of the space, as a chain of pages: each commit writes the change it made to the space, a page
//! naming the one before, and now and then the whole space as a chain's first pages.
//!
//! Written whole at every commit, the space of a file broken into many free extents is many pages, and one run of
//! them: a commit wrote 150 pages of space however little it changed, and found no run that long for one commit in
//! five, which then went to the end of the file (`docs/design.md`, What a commit says of the space). As a chain,
//! each page is a page alone and a commit writes what it changed. Three rules are asked of it:
//!
//! - **A writer that did not make the newest commit reads back to its own.** It reads from the newest page, each held
//!   to what the page after it names, until a page of exactly the commit it has the space of, and does what each page
//!   after it says; reaching the chain's first page first, it does all of it from there. Without the rule it stops at
//!   the first page of a commit no newer than its own, which is the same while the chain is the one it knew, and is
//!   not once a recovery has gone back past its commit.
//! - **The chain before a chain's first page waits under the commit that wrote it**, as any page a commit stops
//!   using, until no checkpoint a recovery may go back to has it. Without the rule it is free at once.
//! - What waits is free again once no holder is older, the checkpoint before the newest among them: the rule of
//!   every page (`reclaim.rs`), here only for what the chains hold.
//!
//! The model is a file of a few pages, the commits one writer at a time makes, each by a process that has followed
//! the newest, two checkpoints held, and a recovery that goes back to either. The space is the free
//! pages and what waits, and a chain's page is known by the commit that wrote it and its place among that commit's
//! pages: one read that finds another there read a page written over. It is asked that every page a follow or a
//! recovery reads is the one the chain names, and that a writer that follows has the space the newest commit said.
//!
//! What it leaves out: the trees, whose pages the rule of every page covers; what a page of the chain says, which a
//! check of the format holds to what it is read as; dropped subtrees, which are entries as what waits is; and a
//! process that does not keep its space across a recovery, which would only read the chain whole.

use std::collections::BTreeMap;

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A follow stops at a page of exactly the commit it has the space of. Without it, at the first no newer.
    pub a_follow_stops_at_its_own_commit: bool,
    /// The chain before a chain's first page waits under the commit that wrote it. Without it, it is free at once.
    pub the_chain_before_waits: bool,
}

impl Protocol {
    /// Both.
    pub const DESIGN: Protocol = Protocol { a_follow_stops_at_its_own_commit: true, the_chain_before_waits: true };
}

/// How many pages the file has.
const PAGES: u8 = 8;
/// How many processes there are.
const PROCESSES: usize = 2;
/// How many pages the whole space takes, as a chain's first.
const WHOLE: usize = 2;

/// A file, its processes, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Chained {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run.
    pub commits: u8,
    /// Recoveries.
    pub recoveries: u8,
    /// How many pages a chain has before the next commit begins another.
    pub longest: usize,
}

/// A page of a chain: the commit that wrote it, and its place among that commit's pages.
type Id = (u8, u8);

/// A commit's space: the free pages, and what waits, under the commit that stopped using it.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
struct Space {
    free: u8,
    waiting: Vec<(u8, u8)>,
}

impl Space {
    /// What it is with a change done to it: the free pages taken and given, and what waits taken and added.
    fn changed(&self, change: &Change) -> Space {
        let free = (self.free & !change.taken) | change.given;
        let mut waiting: Vec<(u8, u8)> =
            self.waiting.iter().copied().filter(|entry| !change.released.contains(entry)).collect();
        waiting.extend(change.queued.iter().copied());
        waiting.sort_unstable();
        waiting.dedup();
        Space { free, waiting }
    }

    /// The change from `self` to `after`.
    fn to(&self, after: &Space) -> Change {
        Change {
            taken: self.free & !after.free,
            given: after.free & !self.free,
            released: self.waiting.iter().copied().filter(|entry| !after.waiting.contains(entry)).collect(),
            queued: after.waiting.iter().copied().filter(|entry| !self.waiting.contains(entry)).collect(),
        }
    }
}

/// What a page of the chain says: how the space changed.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
struct Change {
    taken: u8,
    given: u8,
    released: Vec<(u8, u8)>,
    queued: Vec<(u8, u8)>,
}

/// A commit as its words say it: its chain, the first page first, each with what it says.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Commit {
    number: u8,
    chain: Vec<(u8, Id)>,
    /// What each commit of the chain changed, by its number; the first commit's change is from nothing.
    changes: BTreeMap<u8, Change>,
}

/// One process: the space it has, and the commit it is of, if any.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
struct Process {
    has: Option<(u8, Space)>,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// What each page holds of a chain, if anything was written there.
    pages: [Option<Id>; PAGES as usize],
    /// The newest commit, and the space it says.
    newest: Option<(Commit, Space)>,
    /// The newest checkpoint's commit and the one before it, with their spaces.
    checkpoints: Vec<(Commit, Space)>,
    processes: [Process; PROCESSES],
    /// The next commit's number: never one a commit had, as a new epoch's are not.
    next: u8,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A follow or a recovery read a page of a chain that held something else.
    read_one_written_over: bool,
    /// A process that followed has a space the newest commit did not say.
    followed_wrong: bool,
    /// A follow stopped short of the chain's first page.
    followed_part: bool,
    /// A commit began a chain again.
    began_again: bool,
    /// A process followed after a recovery went back past the commit it had.
    followed_past_a_recovery: bool,
    /// A recovery read a chain whose first page was written by a commit before the one it recovered to.
    recovered_through_a_chain: bool,
}

/// How much of what [`Chained`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    recoveries: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is which process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It follows the newest commit, reading its chain back to the commit it has.
    Follow(usize),
    /// It commits, having followed the newest.
    Commit(usize),
    /// A checkpoint is taken of the newest commit.
    Checkpoint,
    /// A recovery goes back to a checkpoint held, the newest or the one before it, reading its chain whole.
    Recover(usize),
}

/// What reading a chain back from its newest page finds: the pages read, and where it stopped.
struct Read {
    pages: Vec<(u8, Id)>,
    /// The commit after whose page it stopped, or none at the chain's first.
    stopped: Option<u8>,
}

impl Chained {
    /// Read a commit's chain back from its newest page, to a page of the commit `has` or, by the rule, to the first
    /// of a commit no newer; with nothing had, to the chain's first.
    fn read_back(&self, commit: &Commit, has: Option<u8>) -> Read {
        let mut pages = Vec::new();
        for &(page, id) in commit.chain.iter().rev() {
            let stop = has.is_some_and(|has| match self.protocol.a_follow_stops_at_its_own_commit {
                true => id.0 == has,
                false => id.0 <= has,
            });
            if stop {
                return Read { pages, stopped: Some(id.0) };
            }
            pages.push((page, id));
        }
        Read { pages, stopped: None }
    }

    /// The space a read gives: what is had, or nothing, with each change after where it stopped done to it.
    fn space_of(commit: &Commit, read: &Read, had: &Space) -> Space {
        let mut space = match read.stopped {
            Some(_) => had.clone(),
            None => Space::default(),
        };
        for (number, change) in &commit.changes {
            if read.stopped.is_none_or(|stopped| *number > stopped) {
                space = space.changed(change);
            }
        }
        space
    }

    /// Whether every page read holds what the chain names.
    fn whole(system: &System, read: &Read) -> bool {
        read.pages.iter().all(|&(page, id)| system.pages[usize::from(page)] == Some(id))
    }

    /// The commit no holder is older than: the checkpoint before the newest, or the newest checkpoint where there is
    /// one alone, or the newest commit.
    fn held(system: &System) -> Option<u8> {
        match system.checkpoints.as_slice() {
            [.., before, _] => Some(before.0.number),
            [only] => Some(only.0.number),
            [] => system.newest.as_ref().map(|(commit, _)| commit.number),
        }
    }

    /// A commit by a process with the newest commit's space: it takes a page of the chain, or the whole space's
    /// pages as a chain's first; frees what waits that no holder is older than; and says what it made.
    fn commit(&self, system: &mut System, at: usize) -> Option<(Commit, Space, bool)> {
        let number = system.next;
        let (before, mut space) = match &system.newest {
            Some((commit, space)) => (Some(commit.clone()), space.clone()),
            None => (None, Space { free: u8::MAX >> (8 - PAGES), waiting: Vec::new() }),
        };
        // What waits is free again once no holder is older than the commit that stopped using it.
        if let Some(held) = Self::held(system) {
            let (gone, kept): (Vec<_>, Vec<_>) = space.waiting.iter().partition(|(commit, _)| *commit <= held);
            gone.iter().for_each(|(_, page)| space.free |= 1 << page);
            space.waiting = kept;
        }
        let again = before.as_ref().is_none_or(|before| before.chain.len() >= self.longest);
        let wants = if again { WHOLE } else { 1 };
        let mut taken = Vec::new();
        for page in 0..PAGES {
            if taken.len() < wants && space.free & (1 << page) != 0 {
                taken.push(page);
            }
        }
        if taken.len() < wants {
            return None;
        }
        taken.iter().for_each(|page| space.free &= !(1 << page));
        let mut chain = Vec::new();
        let mut changes = BTreeMap::new();
        if again {
            if let Some(before) = &before {
                for &(page, _) in &before.chain {
                    match self.protocol.the_chain_before_waits {
                        true => space.waiting.push((number, page)),
                        false => space.free |= 1 << page,
                    }
                }
                space.waiting.sort_unstable();
            }
            changes.insert(number, Space::default().to(&space));
        } else if let Some(before) = &before {
            let had = system.newest.as_ref().map(|(_, space)| space.clone()).unwrap_or_default();
            chain = before.chain.clone();
            changes = before.changes.clone();
            changes.insert(number, had.to(&space));
        }
        for (at, page) in taken.iter().enumerate() {
            let id = (number, at as u8);
            system.pages[usize::from(*page)] = Some(id);
            chain.push((*page, id));
        }
        let commit = Commit { number, chain, changes };
        system.next += 1;
        system.processes[at].has = Some((number, space.clone()));
        Some((commit, space, again))
    }
}

impl Parted for Chained {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            pages: [None; PAGES as usize],
            newest: None,
            checkpoints: Vec::new(),
            processes: Default::default(),
            next: 1,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let newest = system.newest.as_ref().map(|(commit, _)| commit.number);
        for (at, process) in system.processes.iter().enumerate() {
            let has = process.has.as_ref().map(|(number, _)| *number);
            if has != newest {
                actions.push(Action::Follow(at));
            } else if spent.commits < self.commits {
                actions.push(Action::Commit(at));
            }
        }
        let checkpointed = system.checkpoints.last().map(|(commit, _)| commit.number);
        if newest.is_some() && newest != checkpointed {
            actions.push(Action::Checkpoint);
        }
        if spent.recoveries < self.recoveries {
            for (at, (commit, _)) in system.checkpoints.iter().enumerate() {
                if Some(commit.number) != newest {
                    actions.push(Action::Recover(at));
                }
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Follow(at) => {
                let Some((commit, _)) = system.newest.clone() else { return system };
                let (has, had) = match &system.processes[at].has {
                    Some((number, space)) => (Some(*number), space.clone()),
                    None => (None, Space::default()),
                };
                let read = self.read_back(&commit, has);
                let space = Self::space_of(&commit, &read, &had);
                system.processes[at].has = Some((commit.number, space));
            }
            Action::Commit(at) => {
                if let Some((commit, space, _)) = self.commit(&mut system, at) {
                    system.newest = Some((commit, space));
                }
            }
            Action::Checkpoint => {
                let newest = system.newest.clone().expect("there is a commit");
                system.checkpoints.push(newest);
                if system.checkpoints.len() > 2 {
                    system.checkpoints.remove(0);
                }
            }
            Action::Recover(at) => {
                // Back to a checkpoint: what came after it is lost, the checkpoints after it among it, and the next
                // commit's number is new.
                let (commit, _) = system.checkpoints[at].clone();
                system.checkpoints.truncate(at + 1);
                let read = self.read_back(&commit, None);
                let space = Self::space_of(&commit, &read, &Space::default());
                system.newest = Some((commit, space));
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Follow(at) => {
                let Some((commit, said)) = &before.newest else { return ghost };
                let has = before.processes[at].has.as_ref().map(|(number, _)| *number);
                let read = self.read_back(commit, has);
                ghost.read_one_written_over |= !Self::whole(before, &read);
                ghost.followed_part |= read.stopped.is_some();
                ghost.followed_wrong |= after.processes[at].has.as_ref().map(|(_, space)| space) != Some(said);
                ghost.followed_past_a_recovery |= has.is_some_and(|has| has > commit.number);
            }
            Action::Commit(_) => {
                let began = after.newest.as_ref().is_some_and(|(commit, _)| {
                    commit.chain.first().is_some_and(|(_, id)| id.0 == commit.number)
                        && before.newest.is_some()
                });
                ghost.began_again |= began;
            }
            Action::Recover(at) => {
                let (commit, _) = &before.checkpoints[at];
                let read = self.read_back(commit, None);
                ghost.read_one_written_over |= !Self::whole(before, &read);
                ghost.recovered_through_a_chain |= commit.chain.first().is_some_and(|(_, id)| id.0 < commit.number);
            }
            Action::Checkpoint => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commit(_) => spent.commits += 1,
            Action::Recover(_) => spent.recoveries += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::State;

    /// Every page a follow or a recovery read held what its chain names.
    pub fn no_page_read_was_written_over(state: &State) -> bool {
        !state.ghost.read_one_written_over
    }

    /// Every process that followed has the space the newest commit said.
    pub fn a_follow_has_what_the_newest_said(state: &State) -> bool {
        !state.ghost.followed_wrong
    }

    /// A follow stopped short of the chain's first page.
    pub fn a_follow_reads_part_of_a_chain(state: &State) -> bool {
        state.ghost.followed_part
    }

    /// A commit began a chain again.
    pub fn a_chain_is_begun_again(state: &State) -> bool {
        state.ghost.began_again
    }

    /// A process followed after a recovery went back past the commit it had.
    pub fn a_follow_comes_after_a_recovery_past_it(state: &State) -> bool {
        state.ghost.followed_past_a_recovery
    }

    /// A recovery read a chain begun before the commit it went back to.
    pub fn a_recovery_reads_a_chain_of_several(state: &State) -> bool {
        state.ghost.recovered_through_a_chain
    }
}

#[cfg(test)]
mod tests {
    use super::{Chained, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: Chained = Chained { protocol: Protocol::DESIGN, commits: 9, recoveries: 2, longest: 3 };

    fn safety(model: &Chained) -> Check<'_, Chained> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("no page read was written over", holds::no_page_read_was_written_over)
            .always("a follow has what the newest said", holds::a_follow_has_what_the_newest_said)
    }

    // holds: space.said-as-a-chain
    #[test]
    fn a_chain_read_back_is_the_space_its_commit_said() {
        let report = safety(&RUN)
            .sometimes("a follow reads part of a chain", holds::a_follow_reads_part_of_a_chain)
            .sometimes("a chain is begun again", holds::a_chain_is_begun_again)
            .sometimes("a follow comes after a recovery past it", holds::a_follow_comes_after_a_recovery_past_it)
            .sometimes("a recovery reads a chain of several", holds::a_recovery_reads_a_chain_of_several)
            .run();
        report.assert_holds();
        eprintln!("space_log: {} states, depth {}", report.states, report.depth);
    }

    /// A follow that stops at the first page of a commit no newer than its own, after a recovery went back past that
    /// commit, does to the space it had what came after a commit it never had.
    #[test]
    fn a_follow_that_stops_at_an_older_commit_has_another_space() {
        let protocol = Protocol { a_follow_stops_at_its_own_commit: false, ..Protocol::DESIGN };
        let report = safety(&Chained { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*property, "a follow has what the newest said");
        eprintln!("space_log: broken by stopping short, in {} steps", trace.steps.len());
    }

    /// The chain before a chain's first page, free at once, is written over while the checkpoint a recovery goes back
    /// to still names it.
    #[test]
    fn a_chain_freed_when_it_is_begun_again_is_written_over_under_a_checkpoint() {
        let protocol = Protocol { the_chain_before_waits: false, ..Protocol::DESIGN };
        let report = safety(&Chained { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*property, "no page read was written over");
        eprintln!("space_log: broken by freeing the chain before, in {} steps", trace.steps.len());
    }
}
