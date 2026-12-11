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
//! The design's answer, which this models: **an epoch begins with a commit that says where the epoch before it
//! ended**, the place of the last commit of it in the history, and **a number of an earlier epoch is answered
//! by its own epoch's end, and only once the commit that says so is durable**: durable if its place is not past
//! that end, lost if it is, and lost if a durable epoch commit follows its epoch and says nothing of it. It is
//! never compared with a number of another epoch.
//!
//! **Readable is not written.** A sync that fails may leave some of what it was given marked clean and not
//! written: readable from the cache until a power loss, and then gone. A recovery keeps what it can read, and
//! appends it again for the next sync to write. Until that sync, what it kept is not durable, and nor is the
//! epoch commit that names the end. A power loss takes back anything not yet written, in order: the history
//! is what reached the disk, up to the first record that did not.
//!
//! **An answer is of one session as the caller knew it.** The caller answers by what it last caught up to: the
//! epoch it knew and the epoch commits its tree held, with the durable number read after, and not under the writer
//! lock, since a sync raises it without the lock. A recovery between the two moves the durable number into an
//! epoch the caller does not know of, and a number the recovery lost is before it. So the caller reads, after the
//! durable number, that its session has neither failed nor been recovered since it caught up, and is answered
//! nothing if it has: it is expired, attaches again, and asks again.
//!
//! What is modelled: a writer; a sync, which writes everything and publishes durable the newest commit; a sync
//! that fails, having written a prefix of the unsynced stretch, left some after it readable and not written, and
//! lost the rest; a recovery with processes attached, which keeps what is readable, appends the epoch commit and
//! begins the new epoch; a power loss at any time, after which a recovery finds nobody there and the epoch commit
//! is appended at the session's first write, or at its first sync if no write comes first; and one caller that holds
//! a number, catches up at any time, and asks, until a power loss takes it. What is left out is everything
//! `journal.rs`, `failed_sync.rs` and `poison.rs` hold of how each of those is done.
//!
//! **A number is answered without a write.** After a power loss the newest commit of the history is of the epoch
//! before the session's, and only the session's epoch commit says where that epoch ended. A caller that holds it and
//! asks to have it made durable is answered by syncs alone: a sync in a session whose epoch commit is yet to be
//! appended appends it, and syncs it with the rest. Left to the first write, a number held where nothing more is
//! written is never answered.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A number of an earlier epoch is answered by where its epoch ended. Without this it is compared with the
    /// durable number, as a number of the current epoch is.
    pub answered_by_its_epochs_end: bool,
    /// The end is believed only once the epoch commit that says it is durable. Without this it is believed as
    /// soon as recovery has appended it.
    pub end_believed_once_durable: bool,
    /// A recovery begins a new epoch. Without this the epoch goes on, and the next commit is given the place
    /// after the last one kept, which a lost commit had.
    pub recovery_begins_an_epoch: bool,
    /// After it reads the durable number, the caller reads that its session has neither failed nor been recovered
    /// since it caught up, and is answered nothing if it has. Without this the durable number read is compared
    /// whatever has happened since.
    pub answered_in_the_session_it_knew: bool,
    /// A sync in a session whose epoch commit is yet to be appended appends it first. Without this only a commit
    /// does, and a number of the epoch before is not answered while nothing is committed.
    pub sync_begins_a_pending_epoch: bool,
    /// A number of an epoch before the newest commit's, with no end of its epoch believed, is lost once the newest
    /// commit's epoch commit is durable, whether or not that commit says where an epoch ended: one that says none
    /// began a history that was lost whole, and the number's epoch is not in it. Without this only an epoch commit
    /// that says where an epoch ended answers lost, and after a history lost whole the number is never answered.
    pub lost_once_a_later_epoch_is_durable: bool,
    /// The caller's own sync, a wait for its number, syncs for a number of an epoch before the newest commit's to that
    /// epoch's first commit, which is its epoch commit: what answers the number. Without this it syncs to the number,
    /// which is already durable where its epoch's end is not yet believed, and syncs nothing (issue 370).
    pub a_wait_for_an_earlier_epoch_syncs_to_the_newest_epochs_first: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        answered_by_its_epochs_end: true,
        end_believed_once_durable: true,
        recovery_begins_an_epoch: true,
        answered_in_the_session_it_knew: true,
        sync_begins_a_pending_epoch: true,
        lost_once_a_later_epoch_is_durable: true,
        a_wait_for_an_earlier_epoch_syncs_to_the_newest_epochs_first: true,
    };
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
    /// Losses of power in the run.
    pub power_losses: u8,
}

/// What the answer to whether a number is durable is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Answer {
    /// Its commit is on disk.
    Durable,
    /// Its commit was lost, and never will be.
    Lost,
}

/// A commit of the history.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Commit {
    seq: Seq,
    /// Written to the disk, and not only readable from the cache.
    written: bool,
    /// An epoch commit: the epoch before it in the history, and where that epoch ended.
    ends: Option<(u8, u8)>,
}

/// What the caller last caught up to: the session's epoch, how many recoveries had run, the epoch commits of the
/// history, each with where the epoch before it ended, and the epoch commit of the newest commit's epoch.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Known {
    epoch: u8,
    recoveries: u8,
    ends: Vec<(Seq, (u8, u8))>,
    begun: Option<Seq>,
}

/// What the system holds: the history, what of it is written, the lock file, and the caller.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The commits of the history, in order.
    history: Vec<Commit>,
    /// The epoch being committed in, and whether its epoch commit is yet to be appended.
    epoch: u8,
    epoch_pending: bool,
    /// The durable number published.
    durable: Option<Seq>,
    /// A sync has failed and no recovery has run.
    poisoned: bool,
    /// Recoveries with processes attached, the session's generation.
    recoveries: u8,
    /// The number the caller holds, if any.
    held: Option<Seq>,
    /// What the caller last caught up to.
    known: Known,
}

impl System {
    fn newest(&self) -> Option<Seq> {
        self.history.last().map(|commit| commit.seq)
    }

    fn commit(&mut self, ends: Option<(u8, u8)>) {
        let place = match self.newest() {
            Some(last) if last.epoch == self.epoch => last.place + 1,
            _ => 1,
        };
        self.history.push(Commit { seq: Seq { epoch: self.epoch, place }, written: false, ends });
    }

    /// What a caller catching up now knows.
    fn known(&self) -> Known {
        let ends = self.history.iter().filter_map(|commit| commit.ends.map(|ends| (commit.seq, ends))).collect();
        // Every epoch after the first begins with its epoch commit, whether or not it says where one ended.
        let begun = self.newest().filter(|newest| newest.epoch > 1).map(|newest| Seq { epoch: newest.epoch, place: 1 });
        Known { epoch: self.epoch, recoveries: self.recoveries, ends, begun }
    }

    /// The caller's session has failed, or been recovered, since it caught up.
    fn expired(&self) -> bool {
        self.poisoned || self.recoveries != self.known.recoveries
    }

    /// The epoch commit that begins the current epoch: where the epoch before it in the history ended.
    fn epoch_commit(&mut self) {
        let ends = self.newest().map(|last| (last.epoch, last.place));
        self.commit(ends);
        self.epoch_pending = false;
    }
}

/// What the checks keep.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// Every number a failed sync or a loss of power took.
    lost: Vec<Seq>,
    /// Every number answered durable.
    answered_durable: Vec<Seq>,
    /// A number was answered lost that the history holds.
    kept_answered_lost: bool,
    /// A held number was answered after a recovery, durable, and lost; and one was answered durable while what
    /// recovery kept of its epoch was readable and not yet written.
    answered_durable_through_a_recovery: bool,
    answered_lost_through_a_recovery: bool,
    /// The number held was taken before the last recovery.
    held_through_a_recovery: bool,
    /// A recovery kept a commit that was readable and not written.
    kept_what_was_not_written: bool,
    /// The caller asked after a recovery it had not caught up to, and attached again.
    asked_again_after_a_recovery: bool,
    /// A sync appended the session's epoch commit, a number of the epoch before being held.
    a_sync_began_the_epoch: bool,
}

/// How much of the bounds is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    failures: u8,
    power_losses: u8,
}

/// The three together.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// The writer commits; first, in a session that has not, the epoch commit.
    Commit,
    /// A sync writes every commit, and publishes the newest durable; first, in a session whose epoch commit is yet to
    /// be appended, it appends it.
    Sync,
    /// The caller waits for its number to be durable, as the door's `wait_durable` does, by a sync to it: nothing if
    /// the durable number is not before what it syncs to and no epoch commit is to be appended, and otherwise a sync.
    SyncTo,
    /// A sync fails: of the unsynced commits, the oldest `written` reached the disk, the next `readable` are
    /// marked clean and readable from the cache, and the rest are gone.
    Fails {
        /// How many reached the disk.
        written: u8,
        /// How many after those are readable and not written.
        readable: u8,
    },
    /// Recovery with processes attached keeps what is readable, appends the epoch commit, and begins the epoch.
    Recovers,
    /// The power goes: everything not written is gone, from the first such commit on. Every process goes with
    /// it, and the next session begins its epoch at its first write.
    PowerLoss,
    /// The caller takes the number of the newest commit.
    Holds,
    /// The caller catches up: it learns the epoch and the epoch commits, under the writer lock.
    CatchesUp,
    /// The caller asks whether its number is durable, by what it last caught up to and the durable number now, and
    /// is answered; or, expired, attaches again and is answered nothing.
    Asks,
}

impl Epochs {
    /// A sync now appends the session's epoch commit first.
    fn begins_at_a_sync(&self, system: &System) -> bool {
        self.protocol.sync_begins_a_pending_epoch && system.epoch_pending
    }

    /// What the caller's own sync syncs to for `held`: the number, or the newest commit if it is past it, as the
    /// kernel's `Hold::sync_to` does; or, for a number of an epoch before the newest commit's, under the rule, that
    /// epoch's first commit.
    fn syncs_to(&self, system: &System, held: Seq) -> Seq {
        let newest = system.newest().expect("a number is held, so there is a commit");
        match self.protocol.a_wait_for_an_earlier_epoch_syncs_to_the_newest_epochs_first && held.epoch < newest.epoch {
            true => Seq { epoch: newest.epoch, place: 1 },
            false => held.min(newest),
        }
    }

    /// The caller's own sync syncs nothing: what it syncs to is durable, compared as the kernel compares numbers, and
    /// no epoch commit is to be appended.
    fn syncs_nothing(&self, system: &System, held: Seq) -> bool {
        !self.begins_at_a_sync(system) && system.durable.is_some_and(|durable| durable >= self.syncs_to(system, held))
    }

    /// The caller is expired, and attaches again rather than be answered.
    fn refused(&self, system: &System) -> bool {
        self.protocol.answered_in_the_session_it_knew && system.expired()
    }

    /// What the caller is told of `held`, if anything yet, by what it last caught up to and the durable number now:
    /// a number neither known durable nor known lost is waited on.
    fn answer(&self, system: &System, held: Seq) -> Option<Answer> {
        let known = &system.known;
        if self.protocol.answered_by_its_epochs_end && held.epoch < known.epoch {
            // The epoch commits believed: those durable, or every one there is without the rule.
            let believed = |seq: &Seq| {
                !self.protocol.end_believed_once_durable || system.durable.is_some_and(|durable| *seq <= durable)
            };
            let ends: Vec<(u8, u8)> =
                known.ends.iter().filter(|(seq, _)| believed(seq)).map(|(_, ends)| *ends).collect();
            if let Some(end) = ends.iter().find(|(epoch, _)| *epoch == held.epoch) {
                return Some(if held.place <= end.1 { Answer::Durable } else { Answer::Lost });
            }
            // A believed epoch commit of a later epoch says nothing of it: its epoch did not reach the history.
            if ends.iter().any(|(epoch, _)| *epoch > held.epoch) {
                return Some(Answer::Lost);
            }
            // The epoch commit of a later epoch is durable, and the history to it has no end of this one.
            let durable = |seq: Seq| system.durable.is_some_and(|durable| seq <= durable);
            if self.protocol.lost_once_a_later_epoch_is_durable
                && known.begun.is_some_and(|begun| begun.epoch > held.epoch && durable(begun))
            {
                return Some(Answer::Lost);
            }
            return None;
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
        let mut system = System {
            history: Vec::new(),
            epoch: 1,
            epoch_pending: false,
            durable: None,
            poisoned: false,
            recoveries: 0,
            held: None,
            known: Known { epoch: 1, recoveries: 0, ends: Vec::new(), begun: None },
        };
        system.known = system.known();
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        let unsynced = system.history.iter().filter(|commit| !commit.written).count() as u8;
        if system.poisoned {
            actions.push(Action::Recovers);
        } else {
            if spent.commits < self.commits {
                actions.push(Action::Commit);
            }
            if unsynced > 0 || self.begins_at_a_sync(system) {
                actions.push(Action::Sync);
                if system.held.is_some() {
                    actions.push(Action::SyncTo);
                }
            }
            if unsynced > 0 && spent.failures < self.failures {
                for written in 0..unsynced {
                    actions.extend((0..unsynced - written).map(|readable| Action::Fails { written, readable }));
                }
            }
        }
        if spent.power_losses < self.power_losses {
            actions.push(Action::PowerLoss);
        }
        if system.held.is_none() && !system.history.is_empty() {
            actions.push(Action::Holds);
        }
        // Catching up is refused in a session that has failed, as the writer lock's holder mends it first.
        if !system.poisoned && system.known != system.known() {
            actions.push(Action::CatchesUp);
        }
        if system.held.is_some_and(|held| self.refused(system) || self.answer(system, held).is_some()) {
            actions.push(Action::Asks);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Commit => {
                if system.epoch_pending {
                    system.epoch_commit();
                }
                system.commit(None);
            }
            Action::SyncTo if self.syncs_nothing(&system, system.held.expect("a number is held")) => {}
            Action::Sync | Action::SyncTo => {
                if self.begins_at_a_sync(&system) {
                    system.epoch_commit();
                }
                system.history.iter_mut().for_each(|commit| commit.written = true);
                system.durable = system.newest();
            }
            Action::Fails { written, readable } => {
                let first = system.history.iter().position(|commit| !commit.written).expect("something is unsynced");
                let written_to = first + usize::from(written);
                system.history.iter_mut().take(written_to).for_each(|commit| commit.written = true);
                system.history.truncate(written_to + usize::from(readable));
                system.poisoned = true;
            }
            Action::Recovers => {
                // What is readable is kept, and appended again for the next sync: it is in the history, unwritten.
                if self.protocol.recovery_begins_an_epoch {
                    system.epoch += 1;
                    system.epoch_commit();
                }
                system.poisoned = false;
                system.recoveries += 1;
            }
            Action::PowerLoss => {
                let reached = system.history.iter().position(|commit| !commit.written).unwrap_or(system.history.len());
                system.history.truncate(reached);
                system.durable = system.newest();
                system.held = None;
                system.poisoned = false;
                if self.protocol.recovery_begins_an_epoch {
                    system.epoch += 1;
                    system.epoch_pending = true;
                }
                // The caller is gone with its process; the one that holds a number next opened after.
                system.known = system.known();
            }
            Action::Holds => system.held = system.newest(),
            Action::CatchesUp => system.known = system.known(),
            Action::Asks if self.refused(&system) => system.known = system.known(),
            Action::Asks => system.held = None,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::Fails { .. } | Action::PowerLoss => {
                for commit in before.history.iter().skip(after.history.len()) {
                    if !ghost.lost.contains(&commit.seq) {
                        ghost.lost.push(commit.seq);
                    }
                }
                ghost.lost.sort_unstable();
                if *action == Action::PowerLoss {
                    ghost.held_through_a_recovery = false;
                }
            }
            Action::Recovers => {
                ghost.held_through_a_recovery |= before.held.is_some();
                ghost.kept_what_was_not_written |= before.history.iter().any(|commit| !commit.written);
            }
            Action::Holds => ghost.held_through_a_recovery = false,
            Action::Asks if self.refused(before) => {
                ghost.asked_again_after_a_recovery |= before.recoveries != before.known.recoveries;
            }
            Action::Asks => {
                let held = before.held.expect("a number is held");
                let answer = self.answer(before, held).expect("it is answered");
                let kept = before.history.iter().any(|commit| commit.seq == held);
                match answer {
                    Answer::Durable if !ghost.answered_durable.contains(&held) => {
                        ghost.answered_durable.push(held);
                        ghost.answered_durable.sort_unstable();
                    }
                    Answer::Durable => {}
                    Answer::Lost => ghost.kept_answered_lost |= kept,
                }
                ghost.answered_durable_through_a_recovery |= ghost.held_through_a_recovery && answer == Answer::Durable;
                ghost.answered_lost_through_a_recovery |= ghost.held_through_a_recovery && answer == Answer::Lost;
            }
            Action::SyncTo if self.syncs_nothing(before, before.held.expect("a number is held")) => {}
            Action::Sync | Action::SyncTo => {
                ghost.a_sync_began_the_epoch |=
                    self.begins_at_a_sync(before) && before.held.is_some_and(|held| held.epoch < after.epoch);
            }
            Action::Commit | Action::CatchesUp => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commit => spent.commits += 1,
            Action::Fails { .. } => spent.failures += 1,
            Action::PowerLoss => spent.power_losses += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for it to mean anything.
pub mod holds {
    use super::State;

    /// No number answered durable is ever lost, then or after.
    pub fn no_number_answered_durable_is_lost(state: &State) -> bool {
        !state.ghost.answered_durable.iter().any(|seq| state.ghost.lost.contains(seq))
    }

    /// No number that was kept is answered lost.
    pub fn no_kept_number_is_answered_lost(state: &State) -> bool {
        !state.ghost.kept_answered_lost
    }

    /// No sequence number is given to two commits.
    pub fn no_number_is_given_twice(state: &State) -> bool {
        !state.system.history.iter().any(|commit| state.ghost.lost.contains(&commit.seq))
    }

    /// A number held through a recovery was answered durable.
    pub fn a_number_held_through_a_recovery_is_answered_durable(state: &State) -> bool {
        state.ghost.answered_durable_through_a_recovery
    }

    /// A number held through a recovery was answered lost.
    pub fn a_number_held_through_a_recovery_is_answered_lost(state: &State) -> bool {
        state.ghost.answered_lost_through_a_recovery
    }

    /// A recovery kept a commit that was readable and not written.
    pub fn a_recovery_keeps_what_was_not_written(state: &State) -> bool {
        state.ghost.kept_what_was_not_written
    }

    /// A caller asked after a recovery it had not caught up to, and attached again.
    pub fn a_caller_behind_a_recovery_asks_again(state: &State) -> bool {
        state.ghost.asked_again_after_a_recovery
    }

    /// The caller holds a number.
    pub fn a_number_is_held(state: &State) -> bool {
        state.system.held.is_some()
    }

    /// The caller holds none: what it held was answered, or went with its process.
    pub fn no_number_is_held(state: &State) -> bool {
        state.system.held.is_none()
    }

    /// A sync appended the session's epoch commit while a number of the epoch before was held.
    pub fn a_sync_begins_the_epoch(state: &State) -> bool {
        state.ghost.a_sync_began_the_epoch
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Epochs, Protocol, holds};
    use crate::explore::{Check, Finding, Report};

    const RUN: Epochs = Epochs { protocol: Protocol::DESIGN, commits: 4, failures: 2, power_losses: 1 };

    fn check(model: &Epochs) -> Check<'_, Epochs> {
        Check::new(model)
            .may_end(|_| true)
            .always("no number answered durable is lost", holds::no_number_answered_durable_is_lost)
            .always("no kept number is answered lost", holds::no_kept_number_is_answered_lost)
            .always("no number is given twice", holds::no_number_is_given_twice)
    }

    /// A number held is answered, durable or lost, whatever comes after: fair to syncs, recoveries, catching up and
    /// asking, and to no writer, which may commit nothing more.
    fn answered(model: &Epochs) -> Check<'_, Epochs> {
        Check::new(model)
            .may_end(|_| true)
            .fair(|action| matches!(action, Action::Sync))
            .fair(|action| matches!(action, Action::Recovers))
            .fair(|action| matches!(action, Action::CatchesUp))
            .fair(|action| matches!(action, Action::Asks))
            .leads_to("a number held is answered", holds::a_number_is_held, holds::no_number_is_held)
    }

    /// [`answered`], with no sync but the caller's own: a caller that waits for its number, as the door's
    /// `wait_durable` does, where nobody else syncs.
    fn waited(model: &Epochs) -> Check<'_, Epochs> {
        Check::new(model)
            .limit(20_000_000)
            .may_end(|_| true)
            .fair(|action| matches!(action, Action::SyncTo))
            .fair(|action| matches!(action, Action::Recovers))
            .fair(|action| matches!(action, Action::CatchesUp))
            .fair(|action| matches!(action, Action::Asks))
            .leads_to("a number held is answered", holds::a_number_is_held, holds::no_number_is_held)
    }

    fn without(rule: fn(&mut Protocol)) -> Epochs {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Epochs { protocol, ..RUN }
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
            .sometimes("a recovery keeps what was not written", holds::a_recovery_keeps_what_was_not_written)
            .sometimes("a caller behind a recovery asks again", holds::a_caller_behind_a_recovery_asks_again)
            .run();
        report.assert_holds();
        eprintln!("epochs: {} states, depth {}", report.states, report.depth);
    }

    // holds: durable.answered-by-a-sync
    #[test]
    fn a_number_held_is_answered_by_syncs_with_nothing_committed_after_it() {
        let report = answered(&RUN).sometimes("a sync begins the epoch", holds::a_sync_begins_the_epoch).run();
        report.assert_holds();
        eprintln!("epochs: answered: {} states, depth {}", report.states, report.depth);
    }

    /// A caller that waits for its number by its own syncs, and nobody else syncs, is answered, an earlier epoch's
    /// number included, and every answer is right.
    // holds: durable.answered-by-a-sync
    #[test]
    fn a_number_held_is_answered_by_the_callers_own_syncs() {
        let report = waited(&RUN).run();
        report.assert_holds();
        eprintln!("epochs: waited: {} states, depth {}", report.states, report.depth);
    }

    /// A wait that syncs to an earlier epoch's number finds it durable, by the comparison, where the commit that says
    /// where its epoch ended is not: it syncs nothing, and the number is never answered (issue 370).
    #[test]
    fn a_wait_that_syncs_to_an_earlier_epochs_number_syncs_nothing_and_is_never_answered() {
        let model = without(|rules| rules.a_wait_for_an_earlier_epoch_syncs_to_the_newest_epochs_first = false);
        let report = waited(&model).run();
        match &report.finding {
            Finding::Never { property, trace, round } => {
                eprintln!("epochs: never: {property}, in {} steps, then for ever:", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("epochs:   {action:?}");
                }
                eprintln!("epochs:   for ever: {round:?}");
                assert_eq!(*property, "a number held is answered");
            }
            _ => panic!("{report}"),
        }
    }

    /// Left to the session's first write, the epoch commit that says where the epoch before ended never comes while
    /// nothing is written, and a number of that epoch held after a power loss is never answered.
    #[test]
    fn a_number_held_where_nothing_more_is_written_is_never_answered_if_only_a_write_begins_the_epoch() {
        let model = without(|rules| rules.sync_begins_a_pending_epoch = false);
        let report = answered(&model).run();
        match &report.finding {
            Finding::Never { property, trace, .. } => {
                eprintln!("epochs: never: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("epochs:   {action:?}");
                }
                assert_eq!(*property, "a number held is answered");
            }
            _ => panic!("{report}"),
        }
    }

    /// After a history lost whole, the next epoch commit says where no epoch ended, and a number of an epoch in what
    /// was lost is never answered if only an end answers it lost.
    #[test]
    fn a_number_of_a_history_lost_whole_is_never_answered_if_only_an_end_answers_it_lost() {
        let model = without(|rules| rules.lost_once_a_later_epoch_is_durable = false);
        let report = answered(&model).run();
        match &report.finding {
            Finding::Never { property, .. } => assert_eq!(*property, "a number held is answered"),
            _ => panic!("{report}"),
        }
    }

    /// Compared with the durable number of a later epoch, a number a recovery lost is before it, and is answered
    /// durable.
    #[test]
    fn a_number_compared_across_epochs_is_answered_durable_though_its_commit_was_lost() {
        let model = without(|rules| rules.answered_by_its_epochs_end = false);
        assert_eq!(broken(&check(&model).run()), "no number answered durable is lost");
    }

    /// Believed as soon as recovery appended it, an epoch's end names commits that are readable and not written:
    /// a number among them is answered durable, and the power takes it.
    #[test]
    fn an_end_believed_before_its_commit_is_durable_answers_durable_what_the_power_then_takes() {
        let model = without(|rules| rules.end_believed_once_durable = false);
        assert_eq!(broken(&check(&model).run()), "no number answered durable is lost");
    }

    /// Caught up before a recovery and asking after it, a caller compares a number the recovery lost with a durable
    /// number of the epoch it began, which the caller does not know of.
    #[test]
    fn a_durable_number_read_after_a_recovery_the_caller_did_not_see_answers_durable_a_lost_number() {
        let model = without(|rules| rules.answered_in_the_session_it_knew = false);
        assert_eq!(broken(&check(&model).run()), "no number answered durable is lost");
    }

    /// Without a new epoch, the next commit is given the place a lost one had.
    #[test]
    fn a_recovery_that_goes_on_in_its_epoch_gives_a_lost_number_again() {
        let model = without(|rules| rules.recovery_begins_an_epoch = false);
        assert_eq!(broken(&check(&model).run()), "no number is given twice");
    }
}
