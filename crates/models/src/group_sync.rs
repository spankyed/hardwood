//! Who syncs while a sync is in flight: one sync of the journal at a time across processes, the next for everything
//! committed since, so that a commit waited for is answered in under two syncs however many processes wait (D3b).
//!
//! What was built before this answers a process waiting for durability by a sync of its own, outside the writer
//! lock, and one that a sync in flight does not cover starts another. A drive takes full syncs one after another,
//! so four processes each committing and waiting are answered a sync each, in turn, each waiting for the other three
//! (hardwood-performance, 236 commits a second between four, about one a sync). The rules modelled:
//!
//! - **One sync at a time.** A process that waits for its commit to be durable and finds the durable number short
//!   of it takes the sync lock, waiting for it if another holds it. It is a lock the system lets go of when its
//!   holder dies, as every lock across processes is.
//! - **It looks again under the lock.** The sync it waited behind may have covered its commit: if the durable number
//!   has come to it, it lets the lock go and syncs nothing.
//! - **A sync notes everything committed as it begins**, not only the commit of the process that makes it: so the
//!   next sync after one in flight covers every commit made before it began, whoever made them.
//! - **The durable number is raised only once the sync has returned**, to what it noted, and the lock let go after.
//!
//! The drive here completes syncs in the order they began, which is what a drive that takes them one after another
//! does, and is what makes several in flight cost each waiter a sync for each one ahead of it. A sync covers what
//! was committed before it began. A process dies at any step, with its sync, if it has one in flight, still
//! completing in the drive, and nobody publishing it. The system lets the lock go as its holder dies, so a sync the
//! dead began may still be in the drive as the next holder begins its own: the run's two counts allow one more for
//! each process that died so, and the death is reached.
//!
//! What it leaves out: whose sync vouches for a record (`vouch.rs`: the holder of the sync lock notes what it may
//! publish by the same rule as any process), a sync that fails (`failed_sync.rs`, `poison.rs`), segments (one stands
//! for them), and what a commit holds.

use crate::explore::{Parted, Whole};

/// The processes.
pub const PROCESSES: usize = 3;

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A sync is begun only under the sync lock, so one is in flight at a time.
    pub one_sync_at_a_time: bool,
    /// A process that takes the sync lock looks at the durable number again, and syncs nothing if it has come to its
    /// commit.
    pub looks_again_under_the_lock: bool,
    /// A sync notes every commit made as it begins, and not only the commit of the process that makes it.
    pub notes_everything_committed: bool,
    /// The durable number is raised once the sync has returned, and not as it begins.
    pub raised_after_the_sync: bool,
}

impl Protocol {
    /// The design.
    pub const DESIGN: Protocol = Protocol {
        one_sync_at_a_time: true,
        looks_again_under_the_lock: true,
        notes_everything_committed: true,
        raised_after_the_sync: true,
    };

    /// What was built before D3b: every process that waits syncs for itself.
    pub const BEFORE: Protocol = Protocol { one_sync_at_a_time: false, ..Protocol::DESIGN };
}

/// The model.
#[derive(Clone, Copy, Debug)]
pub struct GroupSync {
    /// The rules.
    pub protocol: Protocol,
    /// Commits made, between all the processes.
    pub commits: u8,
    /// Processes that die.
    pub deaths: u8,
}

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Process {
    /// Not waiting for anything.
    Idle,
    /// Waiting for its commit, of this number, to be durable.
    Waiting(u8),
    /// Holding the sync lock, waiting for its commit.
    Locked(u8),
    /// Its sync is in the drive.
    Syncing {
        /// The commit it waits for.
        commit: u8,
        /// What its sync noted.
        noted: u8,
    },
    /// Its sync has returned.
    Synced {
        /// The commit it waits for.
        commit: u8,
        /// What its sync noted.
        noted: u8,
    },
    /// Dead.
    Dead,
}

impl Process {
    /// The commit it waits for, if it waits.
    #[must_use]
    pub fn waits_for(self) -> Option<u8> {
        match self {
            Process::Waiting(commit)
            | Process::Locked(commit)
            | Process::Syncing { commit, .. }
            | Process::Synced { commit, .. } => Some(commit),
            Process::Idle | Process::Dead => None,
        }
    }
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// The newest commit.
    pub committed: u8,
    /// The newest commit the medium holds.
    pub medium: u8,
    /// The durable number.
    pub durable: u8,
    /// Who holds the sync lock.
    pub lock: Option<u8>,
    /// The syncs in the drive, oldest first: who began each, and what it noted.
    pub drive: Vec<(u8, u8)>,
    /// The processes.
    pub processes: [Process; PROCESSES],
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// For each process that waits, the syncs that completed since its wait began and did not cover its commit.
    pub short: [u8; PROCESSES],
    /// The most of those any process saw.
    pub most_short: u8,
    /// A sync was begun that noted nothing past the durable number.
    pub idle_sync: bool,
    /// A process was answered by a sync another process made.
    pub answered_by_another: bool,
    /// The drive held two syncs at once.
    pub two_in_flight: bool,
    /// Processes that died with a sync of theirs in the drive.
    pub died_syncing: u8,
}

/// How much of the run is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    /// Commits made.
    pub commits: u8,
    /// Processes dead.
    pub deaths: u8,
}

/// A state of the model, whole.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that happens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// The process commits, and waits for its commit to be durable.
    Commits(u8),
    /// The process finds the durable number come to its commit, and is answered.
    Answered(u8),
    /// The process takes the sync lock.
    Takes(u8),
    /// The process, holding the lock, finds its commit durable and lets the lock go.
    LetsGo(u8),
    /// The process begins a sync.
    Begins(u8),
    /// The drive completes its oldest sync.
    Completes,
    /// The process raises the durable number to what its sync noted, lets the lock go, and is answered.
    Raises(u8),
    /// The process dies.
    Dies(u8),
}

impl Action {
    /// The process whose step it is.
    #[must_use]
    pub fn of(self) -> Option<u8> {
        match self {
            Action::Commits(who)
            | Action::Answered(who)
            | Action::Takes(who)
            | Action::LetsGo(who)
            | Action::Begins(who)
            | Action::Raises(who)
            | Action::Dies(who) => Some(who),
            Action::Completes => None,
        }
    }
}

impl Parted for GroupSync {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            committed: 0,
            medium: 0,
            durable: 0,
            lock: None,
            drive: Vec::new(),
            processes: [Process::Idle; PROCESSES],
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if !system.drive.is_empty() {
            actions.push(Action::Completes);
        }
        for who in 0..PROCESSES as u8 {
            let process = system.processes[usize::from(who)];
            match process {
                Process::Idle if spent.commits < self.commits => actions.push(Action::Commits(who)),
                Process::Idle | Process::Dead => {}
                Process::Waiting(commit) => {
                    if system.durable >= commit {
                        actions.push(Action::Answered(who));
                    }
                    if !self.protocol.one_sync_at_a_time {
                        actions.push(Action::Begins(who));
                    } else if system.lock.is_none() {
                        actions.push(Action::Takes(who));
                    }
                }
                Process::Locked(commit) => {
                    if self.protocol.looks_again_under_the_lock && system.durable >= commit {
                        actions.push(Action::LetsGo(who));
                    } else {
                        actions.push(Action::Begins(who));
                    }
                }
                Process::Syncing { .. } => {}
                Process::Synced { .. } => actions.push(Action::Raises(who)),
            }
            if process != Process::Dead && spent.deaths < self.deaths {
                actions.push(Action::Dies(who));
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Commits(who) => {
                system.committed += 1;
                system.processes[usize::from(who)] = Process::Waiting(system.committed);
            }
            Action::Answered(who) => system.processes[usize::from(who)] = Process::Idle,
            Action::Takes(who) => {
                let commit = system.processes[usize::from(who)].waits_for().expect("it waits");
                system.lock = Some(who);
                system.processes[usize::from(who)] = Process::Locked(commit);
            }
            Action::LetsGo(who) => {
                system.lock = None;
                system.processes[usize::from(who)] = Process::Idle;
            }
            Action::Begins(who) => {
                let commit = system.processes[usize::from(who)].waits_for().expect("it waits");
                let noted = if self.protocol.notes_everything_committed { system.committed } else { commit };
                system.drive.push((who, noted));
                if !self.protocol.raised_after_the_sync {
                    system.durable = system.durable.max(noted);
                }
                system.processes[usize::from(who)] = Process::Syncing { commit, noted };
            }
            Action::Completes => {
                let (who, noted) = system.drive.remove(0);
                system.medium = system.medium.max(noted);
                if let Process::Syncing { commit, noted } = system.processes[usize::from(who)] {
                    system.processes[usize::from(who)] = Process::Synced { commit, noted };
                }
            }
            Action::Raises(who) => {
                let Process::Synced { noted, .. } = system.processes[usize::from(who)] else {
                    unreachable!("its sync returned")
                };
                system.durable = system.durable.max(noted);
                if system.lock == Some(who) {
                    system.lock = None;
                }
                system.processes[usize::from(who)] = Process::Idle;
            }
            Action::Dies(who) => {
                // The system lets go of what the dead held; a sync it began goes on in the drive.
                if system.lock == Some(who) {
                    system.lock = None;
                }
                system.processes[usize::from(who)] = Process::Dead;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Commits(who) => ghost.short[usize::from(who)] = 0,
            Action::Dies(who) => {
                ghost.died_syncing += u8::from(matches!(before.processes[usize::from(who)], Process::Syncing { .. }));
            }
            Action::Begins(_) => {
                let (_, noted) = *after.drive.last().expect("it is in the drive");
                ghost.idle_sync |= noted <= before.durable;
                ghost.two_in_flight |= after.drive.len() > 1;
            }
            Action::Completes => {
                let (_, noted) = before.drive[0];
                for who in 0..PROCESSES {
                    if after.processes[who].waits_for().is_some_and(|commit| noted < commit) {
                        ghost.short[who] += 1;
                        ghost.most_short = ghost.most_short.max(ghost.short[who]);
                    }
                }
            }
            // Answered with no sync of its own: by one another process made.
            Action::Answered(_) | Action::LetsGo(_) => ghost.answered_by_another = true,
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commits(_) => spent.commits += 1,
            Action::Dies(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{PROCESSES, Process, State};

    /// The durable number is never past what the medium holds.
    pub fn durable_is_on_the_medium(state: &State) -> bool {
        state.system.durable <= state.system.medium
    }

    /// No more than one sync is in the drive at a time, but for one each process that died with its sync there
    /// began: the system lets go of the lock as its holder dies, and its sync may still be in the drive.
    pub fn one_sync_in_flight(state: &State) -> bool {
        state.system.drive.len() <= 1 + usize::from(state.ghost.died_syncing)
    }

    /// No sync is begun that notes nothing past the durable number.
    pub fn no_sync_for_nothing(state: &State) -> bool {
        !state.ghost.idle_sync
    }

    /// A process that waits sees at most one sync complete that does not cover its commit, but for one more each
    /// process that died with its sync in the drive: it is answered in under two syncs, however many processes wait.
    pub fn answered_in_under_two_syncs(state: &State) -> bool {
        state.ghost.short.iter().all(|short| *short <= 1 + state.ghost.died_syncing)
    }

    /// The process waits for its commit.
    pub fn waits(who: usize) -> impl Fn(&State) -> bool {
        move |state| state.system.processes[who].waits_for().is_some()
    }

    /// The process waits for nothing: answered, or dead.
    pub fn is_done(who: usize) -> impl Fn(&State) -> bool {
        move |state| state.system.processes[who].waits_for().is_none()
    }

    /// Every process is done or dead, and the drive is empty.
    pub fn at_rest(state: &State) -> bool {
        state.system.drive.is_empty()
            && (0..PROCESSES).all(|who| matches!(state.system.processes[who], Process::Idle | Process::Dead))
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, GroupSync, PROCESSES, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: GroupSync = GroupSync { protocol: Protocol::DESIGN, commits: 6, deaths: 2 };

    const NAMES: [&str; PROCESSES] = [
        "the first process, waiting for its commit, is answered or dies",
        "the second process, waiting for its commit, is answered or dies",
        "the third process, waiting for its commit, is answered or dies",
    ];

    /// The properties asked of every run, and runs fair to the drive, to each process's own steps, and to each process
    /// that waits for the sync lock: a lock the system gives to each that waits, however often others take it.
    fn asked(model: &GroupSync) -> Check<'_, GroupSync> {
        let mut check = Check::new(model)
            .may_end(holds::at_rest)
            .limit(20_000_000)
            .always("the durable number is on the medium", holds::durable_is_on_the_medium)
            .always("one sync is in flight at a time", holds::one_sync_in_flight)
            .always("no sync is begun for nothing", holds::no_sync_for_nothing)
            .always("a commit waited for is answered in under two syncs", holds::answered_in_under_two_syncs)
            .fair(|action| matches!(action, Action::Completes));
        for who in 0..PROCESSES as u8 {
            check = check
                .fair(move |action| {
                    action.of() == Some(who)
                        && !matches!(action, Action::Takes(_) | Action::Commits(_) | Action::Dies(_))
                })
                .strongly_fair(move |action| *action == Action::Takes(who));
            check = check.leads_to(
                NAMES[usize::from(who)],
                holds::waits(usize::from(who)),
                holds::is_done(usize::from(who)),
            );
        }
        check
    }

    fn broken(name: &str, protocol: Protocol, property: &str) {
        let report = asked(&GroupSync { protocol, ..RUN }).run();
        let Finding::Broken { property: broke, trace } = &report.finding else { panic!("{name}: {report}") };
        assert_eq!(*broke, property, "{name}");
        eprintln!("group_sync: {name}: broken in {} steps", trace.steps.len());
    }

    // holds: durable.one-sync-at-a-time
    #[test]
    fn one_sync_at_a_time_answers_every_waiter_in_under_two_syncs() {
        let report = asked(&RUN)
            .sometimes("a process is answered by a sync another made", |state| state.ghost.answered_by_another)
            .sometimes("a waiter sees a sync complete that does not cover it", |state| state.ghost.most_short == 1)
            .sometimes("every process has waited at once", |state| {
                state.system.processes.iter().all(|process| process.waits_for().is_some())
            })
            .sometimes("a process dies with its sync in the drive", |state| state.ghost.died_syncing == 1)
            .sometimes("two syncs are in the drive, one of them the dead's", |state| state.ghost.two_in_flight)
            .run();
        report.assert_holds();
        eprintln!("group_sync: design: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn every_process_syncing_for_itself_makes_a_waiter_wait_for_every_sync_ahead_of_it() {
        broken("as built before D3b", Protocol::BEFORE, "one sync is in flight at a time");
        let report = Check::new(&GroupSync { protocol: Protocol::BEFORE, ..RUN })
            .may_end(holds::at_rest)
            .always("a commit waited for is answered in under two syncs", holds::answered_in_under_two_syncs)
            .run();
        let Finding::Broken { trace, .. } = &report.finding else { panic!("before: {report}") };
        eprintln!("group_sync: as built before D3b: a waiter sees two short syncs in {} steps", trace.steps.len());
    }

    #[test]
    fn a_process_that_does_not_look_again_under_the_lock_syncs_for_nothing() {
        let protocol = Protocol { looks_again_under_the_lock: false, ..Protocol::DESIGN };
        broken("no look under the lock", protocol, "no sync is begun for nothing");
    }

    #[test]
    fn a_sync_that_notes_only_its_own_commit_leaves_the_next_waiter_behind_another() {
        let protocol = Protocol { notes_everything_committed: false, ..Protocol::DESIGN };
        broken("notes only its own", protocol, "a commit waited for is answered in under two syncs");
    }

    #[test]
    fn a_durable_number_raised_as_the_sync_begins_runs_past_the_medium() {
        let protocol = Protocol { raised_after_the_sync: false, ..Protocol::DESIGN };
        broken("raised before the sync", protocol, "the durable number is on the medium");
    }
}
