//! Whether a sequence number held through a recovery is durable: answered by the number, never wrongly.
//!
//! A caller holds the sequence number of a commit it made, or of a snapshot it read, and asks whether it is
//! durable: `commit.durable.wait()`, and a reader's output gate (`docs/design.md`, Commit). Within one epoch the
//! answer is a comparison: the number is durable once the durable number is not before it. Across a recovery it
//! is not. A recovery after a failed sync runs with processes attached, keeps the commits whose records it can
//! read, loses the rest, and begins a new epoch; and every number of the new epoch is after every number of the
//! old one. So a number of a commit the recovery lost is, by comparison, before the new durable number, and would
//! be answered durable.
//!
//! The design's answer, which this models: **the epoch record says where the epoch before it ended**, the place
//! of the last commit of that epoch the recovery kept, and **a number of another epoch than the current one is
//! answered by its own epoch's end**: durable if its place is not past that end, lost if it is. It is never
//! compared with a number of another epoch.
//!
//! What is modelled: a writer that commits; a sync that publishes durable what it covers; a sync that fails, after
//! which the system has written some of the unsynced stretch, a prefix of it in the order it was appended, and
//! lost the rest; a recovery that keeps what was written and begins a new epoch; and one caller that holds a
//! number, through any number of recoveries, and asks. What is left out is everything `journal.rs`,
//! `failed_sync.rs` and `poison.rs` hold of how each of those is done.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A number of another epoch than the current one is answered by where its epoch ended. Without this it is
    /// compared with the durable number, as a number of the current epoch is.
    pub answered_by_its_epochs_end: bool,
    /// A recovery begins a new epoch. Without this the epoch goes on, and the next commit is given the place
    /// after the last one kept, which a lost commit had.
    pub recovery_begins_an_epoch: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol { answered_by_its_epochs_end: true, recovery_begins_an_epoch: true };
}

/// A sequence number: the epoch, and the commit's place in it. Places are counted from 1.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Seq {
    /// The session's epoch, counted from 1.
    pub epoch: u8,
    /// The commit's place in it.
    pub place: u8,
}

/// One database, one writer, and one caller that holds a number.
#[derive(Clone, Copy, Debug)]
pub struct Epochs {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run.
    pub commits: u8,
    /// Syncs that fail in the run.
    pub failures: u8,
}

/// What the answer to whether a number is durable is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Answer {
    /// Its commit is on disk.
    Durable,
    /// Its commit was lost, and never will be.
    Lost,
}

/// What the system holds: the history, what of it is on disk, the lock file, and the caller.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The commits of the history, in order, each with whether it is on disk.
    history: Vec<(Seq, bool)>,
    /// The epoch being committed in.
    epoch: u8,
    /// The durable number published.
    durable: Option<Seq>,
    /// A sync has failed and no recovery has run.
    poisoned: bool,
    /// Where each epoch before the current one ended: the place of its last commit kept, 0 for none.
    ends: Vec<u8>,
    /// The number the caller holds, if any.
    held: Option<Seq>,
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// Every number a recovery lost.
    lost: Vec<Seq>,
    /// A number was answered durable that a recovery lost.
    lost_answered_durable: bool,
    /// A number was answered lost that no recovery lost.
    kept_answered_lost: bool,
    /// A held number was answered after a recovery, durable, and lost.
    answered_durable_through_a_recovery: bool,
    answered_lost_through_a_recovery: bool,
    /// The number held was taken before the last recovery.
    held_through_a_recovery: bool,
}

/// How much of the bounds is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    failures: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// The writer commits.
    Commit,
    /// A sync covers every commit, and publishes the newest durable.
    Sync,
    /// A sync fails, having written this many of the unsynced commits, the oldest first, and lost the rest.
    Fails(u8),
    /// Recovery keeps what was written, and the next commit is of a new epoch.
    Recovers,
    /// The caller takes the number of the newest commit.
    Holds,
    /// The caller asks whether its number is durable, and is answered.
    Asks,
}

impl Epochs {
    /// What the caller is told of `held`, if anything yet: a number not yet durable and not known lost is waited
    /// on.
    fn answer(&self, system: &System, held: Seq) -> Option<Answer> {
        if self.protocol.answered_by_its_epochs_end && held.epoch < system.epoch {
            let end = system.ends[usize::from(held.epoch) - 1];
            return Some(if held.place <= end { Answer::Durable } else { Answer::Lost });
        }
        // Within the epoch, or by comparison: durable once the durable number is not before it.
        system.durable.filter(|durable| held <= *durable).map(|_| Answer::Durable)
    }
}

impl Parted for Epochs {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system =
            System { history: Vec::new(), epoch: 1, durable: None, poisoned: false, ends: Vec::new(), held: None };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let unsynced = system.history.iter().filter(|(_, on_disk)| !on_disk).count() as u8;
        if system.poisoned {
            actions.push(Action::Recovers);
        } else {
            if spent.commits < self.commits {
                actions.push(Action::Commit);
            }
            if unsynced > 0 {
                actions.push(Action::Sync);
                if spent.failures < self.failures {
                    actions.extend((0..unsynced).map(Action::Fails));
                }
            }
        }
        if system.held.is_none() && !system.history.is_empty() {
            actions.push(Action::Holds);
        }
        if system.held.is_some_and(|held| self.answer(system, held).is_some()) {
            actions.push(Action::Asks);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Commit => {
                let place = match system.history.last() {
                    Some((last, _)) if last.epoch == system.epoch => last.place + 1,
                    _ => 1,
                };
                system.history.push((Seq { epoch: system.epoch, place }, false));
            }
            Action::Sync => {
                system.history.iter_mut().for_each(|(_, on_disk)| *on_disk = true);
                system.durable = system.history.last().map(|(seq, _)| *seq);
            }
            Action::Fails(written) => {
                // What the system wrote is the first so many of what was unsynced; the rest it gave up on.
                let first = system.history.iter().position(|(_, on_disk)| !on_disk).expect("something is unsynced");
                let kept = first + usize::from(written);
                system.history.iter_mut().take(kept).for_each(|(_, on_disk)| *on_disk = true);
                system.history.truncate(kept);
                system.poisoned = true;
            }
            Action::Recovers => {
                let end =
                    system.history.last().filter(|(seq, _)| seq.epoch == system.epoch).map_or(0, |(seq, _)| seq.place);
                if self.protocol.recovery_begins_an_epoch {
                    system.ends.push(end);
                    system.epoch += 1;
                }
                system.durable = system.history.last().map(|(seq, _)| *seq);
                system.poisoned = false;
            }
            Action::Holds => system.held = system.history.last().map(|(seq, _)| *seq),
            Action::Asks => system.held = None,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Fails(_) => {
                // What the failed sync gave up on is lost, by the number it had.
                let gone = before.history.iter().skip(after.history.len()).map(|(seq, _)| *seq);
                ghost.lost.extend(gone);
            }
            Action::Recovers => ghost.held_through_a_recovery |= before.held.is_some(),
            Action::Holds => ghost.held_through_a_recovery = false,
            Action::Asks => {
                let held = before.held.expect("a number is held");
                let answer = self.answer(before, held).expect("it is answered");
                let lost = ghost.lost.contains(&held);
                ghost.lost_answered_durable |= answer == Answer::Durable && lost;
                ghost.kept_answered_lost |= answer == Answer::Lost && !lost;
                ghost.answered_durable_through_a_recovery |= ghost.held_through_a_recovery && answer == Answer::Durable;
                ghost.answered_lost_through_a_recovery |= ghost.held_through_a_recovery && answer == Answer::Lost;
            }
            Action::Commit | Action::Sync => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commit => spent.commits += 1,
            Action::Fails(_) => spent.failures += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for it to mean anything.
pub mod holds {
    use super::State;

    /// No number a recovery lost is answered durable.
    pub fn no_lost_number_is_answered_durable(state: &State) -> bool {
        !state.ghost.lost_answered_durable
    }

    /// No number that was kept is answered lost.
    pub fn no_kept_number_is_answered_lost(state: &State) -> bool {
        !state.ghost.kept_answered_lost
    }

    /// No sequence number is given to two commits.
    pub fn no_number_is_given_twice(state: &State) -> bool {
        let issued = state.system.history.iter().map(|(seq, _)| *seq);
        !issued.into_iter().any(|seq| state.ghost.lost.contains(&seq))
    }

    /// A number held through a recovery was answered durable.
    pub fn a_number_held_through_a_recovery_is_answered_durable(state: &State) -> bool {
        state.ghost.answered_durable_through_a_recovery
    }

    /// A number held through a recovery was answered lost.
    pub fn a_number_held_through_a_recovery_is_answered_lost(state: &State) -> bool {
        state.ghost.answered_lost_through_a_recovery
    }
}

#[cfg(test)]
mod tests {
    use super::{Epochs, Protocol, holds};
    use crate::explore::{Check, Finding, Report};

    const RUN: Epochs = Epochs { protocol: Protocol::DESIGN, commits: 5, failures: 2 };

    fn check(model: &Epochs) -> Check<'_, Epochs> {
        Check::new(model)
            .may_end(|_| true)
            .always("no lost number is answered durable", holds::no_lost_number_is_answered_durable)
            .always("no kept number is answered lost", holds::no_kept_number_is_answered_lost)
            .always("no number is given twice", holds::no_number_is_given_twice)
    }

    fn broken(report: &Report<Epochs>) -> &'static str {
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("epochs: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("epochs:   {action:?}");
                }
                property
            }
            _ => panic!("{report}"),
        }
    }

    // holds: durable.answered-by-its-epoch
    #[test]
    fn a_number_held_through_recoveries_is_answered_as_what_became_of_its_commit() {
        let report = check(&RUN)
            .sometimes(
                "a number held through a recovery is answered durable",
                holds::a_number_held_through_a_recovery_is_answered_durable,
            )
            .sometimes(
                "a number held through a recovery is answered lost",
                holds::a_number_held_through_a_recovery_is_answered_lost,
            )
            .run();
        report.assert_holds();
        eprintln!("epochs: {} states, depth {}", report.states, report.depth);
    }

    /// Compared with the durable number of a later epoch, a number a recovery lost is before it, and is answered
    /// durable.
    #[test]
    fn a_number_compared_across_epochs_is_answered_durable_though_its_commit_was_lost() {
        let model = Epochs { protocol: Protocol { answered_by_its_epochs_end: false, ..Protocol::DESIGN }, ..RUN };
        assert_eq!(broken(&check(&model).run()), "no lost number is answered durable");
    }

    /// Without a new epoch, the next commit is given the place a lost one had.
    #[test]
    fn a_recovery_that_goes_on_in_its_epoch_gives_a_lost_number_again() {
        let model = Epochs { protocol: Protocol { recovery_begins_an_epoch: false, ..Protocol::DESIGN }, ..RUN };
        assert_eq!(broken(&check(&model).run()), "no number is given twice");
    }
}
