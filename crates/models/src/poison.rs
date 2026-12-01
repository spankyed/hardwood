//! Recovery with processes attached: what a failed sync sets off.
//!
//! When a sync fails, what the kernel holds in memory can no longer be made durable by asking again, and the
//! session has to end: `docs/design.md` sets a poison flag, makes no further commit, and recovers. `session.rs`
//! has recovery when nobody is there. This is the other case: the processes are all still there, each with the
//! database open and its own lock held, and some of them are doing nothing and will not look at a flag until
//! they next do something.
//!
//! So recovery does not wait for them. The lock file carries a generation, and a process is attached under one.
//! Recovery raises it as it ends, in the step that clears the flag, and from then every process attached under
//! the old one is expired, whatever it is doing:
//!
//! - **The flag is kept until recovery has ended.** While it is set nothing is given and nothing committed, so it
//!   covers the recovery itself; and a recovery that dies part-way leaves it set, which is what tells the next
//!   process that there is still one to finish.
//! - **A read ends by checking the flag.** Between a sync failing and a recovery, the data file may give a page as
//!   it was before a commit: the system gave up on the new one and has since evicted it.
//! - **A read ends by checking the generation**, as it already ends by checking its own slot, and is given only
//!   if the generation is the one its process attached under. That is what refuses a read that was under way
//!   when recovery ended and the flag was cleared.
//! - **A writer checks the generation and the flag once it holds the writer lock**, and commits only if the
//!   generation is its own and the flag is not set.
//! - **Recovery takes the writer lock**, so a commit that had passed its check is finished before recovery
//!   begins.
//!
//! When the generation is raised, between the start of recovery and the clearing of the flag, makes no
//! difference: the flag covers all of it. The model raises it with the clearing, and so does the design, where
//! the flag is a bit of the generation's word: recovery ends in one store, and a read ends with one load of that
//! word and one compare. They are two rules here, and two checks, so that each can be left out alone.
//!
//! An expired process leaves and attaches again, by the ordinary way in. One that is idle stays as it is, harms
//! nothing, and finds out when it next acts.
//!
//! What it leaves out: how a process attaches and which locks say it is there, which is `session.rs`, and here
//! one step; a lock that outlives its holder, likewise; and what recovery does, which is `journal.rs`.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// The process that recovers takes the writer lock before it begins.
    pub recovery_takes_the_writer_lock: bool,
    /// The flag is cleared when recovery has ended, and not when it begins.
    pub the_flag_is_kept_until_recovery_ends: bool,
    /// A read is given only if, as it ends, the generation is the one its process attached under.
    pub a_read_ends_by_checking_the_generation: bool,
    /// A read is given only if, as it ends, the flag is not set.
    pub a_read_ends_by_checking_the_flag: bool,
    /// A writer that has the writer lock commits only if the generation is its own and the flag is not set.
    pub a_writer_checks_under_the_writer_lock: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        recovery_takes_the_writer_lock: true,
        the_flag_is_kept_until_recovery_ends: true,
        a_read_ends_by_checking_the_generation: true,
        a_read_ends_by_checking_the_flag: true,
        a_writer_checks_under_the_writer_lock: true,
    };
}

/// [`PROCESSES`] processes on one database, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Poisoned {
    /// The rules in force.
    pub protocol: Protocol,
    /// Times a process attaches.
    pub attaches: u8,
    /// Reads begun.
    pub reads: u8,
    /// Commits begun.
    pub commits: u8,
    /// Syncs that fail, each setting the flag.
    pub failed_syncs: u8,
    /// Processes that die, at any step.
    pub deaths: u8,
}

/// How many processes there are.
pub const PROCESSES: usize = 3;

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum At {
    /// It does not have the database open.
    Away,
    /// It has the database open and is doing nothing.
    Attached,
    /// It is reading.
    Reading,
    /// It holds the writer lock and has not yet looked at the generation or the flag.
    HoldsTheWriterLock,
    /// It looked, was allowed, and is about to commit.
    Allowed,
    /// It found the flag set, holds the recovery lock, and is to recover.
    ToRecover,
    /// It is recovering.
    Recovering,
}

/// One thing that can happen. The number is the process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It attaches to a database whose flag is not set, under the generation it finds.
    Attaches(usize),
    /// It lets the database go, as a process does that closes it or that found itself expired.
    Leaves(usize),
    /// It begins a read.
    BeginsToRead(usize),
    /// It ends the read, and the read is given or refused.
    EndsReading(usize),
    /// It takes the writer lock, to commit.
    TakesTheWriterLock(usize),
    /// Holding the writer lock, it looks at the generation and the flag, and goes on or gives the lock back.
    Looks(usize),
    /// It commits, and lets the writer lock go.
    Commits(usize),
    /// A sync it made fails, and it sets the flag.
    SetsTheFlag(usize),
    /// It finds the flag set and takes the recovery lock, to recover.
    FindsTheFlag(usize),
    /// Having found the flag, it takes the writer lock, to recover under.
    TakesTheWriterLockToRecover(usize),
    /// It begins recovery: from here until it ends, the state is not to be read or written.
    BeginsRecovery(usize),
    /// It ends recovery, raises the generation, clears the flag, lets its locks go, and is attached under the new
    /// generation.
    EndsRecovery(usize),
    /// It dies, and the system lets go of what it held.
    Dies(usize),
}

/// What the processes and the lock file hold: everything a step can read.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    at: [At; PROCESSES],
    /// Which processes are attached under a generation that has since been raised, a bit each. A process knows
    /// this of itself: it compares the generation it attached under with the lock file's.
    expired: u8,
    recovery_lock: Option<usize>,
    writer_lock: Option<usize>,
    /// The flag a failed sync sets.
    flag: bool,
}

/// What the checks keep. No process can know any of it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Ghost {
    /// The state is what the last recovery left: no recovery is part-way.
    whole: bool,
    /// The reads under way that a recovery has had its hands on, or a failed sync been found under, since they
    /// began, a bit a process.
    touched: u8,
    /// A read was given that was touched.
    misread: bool,
    /// A commit was made by an expired process, or to a state a recovery was rewriting.
    miscommitted: bool,
    /// A process attached to a state that a recovery had begun on and not finished.
    misattached: bool,
    seen: Seen,
}

/// How much of what a run may do has been done.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    attaches: u8,
    reads: u8,
    commits: u8,
    failed_syncs: u8,
    deaths: u8,
}

/// The three together, which a check is given.
pub type State = Whole<System, Ghost, Spent>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    /// A read that a recovery had touched was refused.
    a_read_refused: bool,
    /// A writer that had waited for the lock through a recovery was sent away when it looked.
    a_writer_sent_away: bool,
    /// A recovery ended while a process that was attached before it was still attached and idle.
    recovered_past_the_idle: bool,
    /// A process died recovering, and none has recovered since; and one then did.
    died_recovering: bool,
    recovered_after_a_death: bool,
    /// A commit was made after a recovery.
    committed_after_recovery: bool,
    recovered: bool,
}

impl System {
    fn is_expired(&self, process: usize) -> bool {
        self.expired & (1 << process) != 0
    }

    /// The processes that are reading, a bit each.
    fn reading(&self) -> u8 {
        (0..PROCESSES).fold(0, |all, process| all | (u8::from(self.at[process] == At::Reading) << process))
    }
}

impl Poisoned {
    /// What a read's end comes to: refused, by the generation or by the flag.
    fn refuses_the_read(&self, system: &System, process: usize) -> bool {
        (self.protocol.a_read_ends_by_checking_the_generation && system.is_expired(process))
            || (self.protocol.a_read_ends_by_checking_the_flag && system.flag)
    }

    /// What a writer's look comes to: sent away, by the generation or by the flag.
    fn sends_the_writer_away(&self, system: &System, process: usize) -> bool {
        self.protocol.a_writer_checks_under_the_writer_lock && (system.is_expired(process) || system.flag)
    }

    /// What a process may do next.
    fn next(&self, system: &System, spent: &Spent, process: usize, actions: &mut Vec<Action>) {
        let writer_lock_free = system.writer_lock.is_none();
        match system.at[process] {
            At::Away => {
                // The way in is serialized by the recovery lock, and one step here.
                if system.recovery_lock.is_none() {
                    if system.flag {
                        actions.push(Action::FindsTheFlag(process));
                    } else if spent.attaches < self.attaches {
                        actions.push(Action::Attaches(process));
                    }
                }
            }
            At::Attached => {
                actions.push(Action::Leaves(process));
                if spent.reads < self.reads {
                    actions.push(Action::BeginsToRead(process));
                }
                if spent.commits < self.commits && writer_lock_free {
                    actions.push(Action::TakesTheWriterLock(process));
                }
                if spent.failed_syncs < self.failed_syncs && !system.flag && !system.is_expired(process) {
                    actions.push(Action::SetsTheFlag(process));
                }
            }
            At::Reading => actions.push(Action::EndsReading(process)),
            At::HoldsTheWriterLock => actions.push(Action::Looks(process)),
            At::Allowed => actions.push(Action::Commits(process)),
            At::ToRecover => {
                let holds = system.writer_lock == Some(process);
                if self.protocol.recovery_takes_the_writer_lock && !holds {
                    if writer_lock_free {
                        actions.push(Action::TakesTheWriterLockToRecover(process));
                    }
                } else {
                    actions.push(Action::BeginsRecovery(process));
                }
            }
            At::Recovering => actions.push(Action::EndsRecovery(process)),
        }
    }
}

impl Parted for Poisoned {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system =
            System { at: [At::Away; PROCESSES], expired: 0, recovery_lock: None, writer_lock: None, flag: false };
        // A database that an earlier session recovered and nobody has open.
        let ghost = Ghost {
            whole: true,
            touched: 0,
            misread: false,
            miscommitted: false,
            misattached: false,
            seen: Seen::default(),
        };
        vec![Whole { system, ghost, spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for process in 0..PROCESSES {
            self.next(system, spent, process, &mut actions);
            if system.at[process] != At::Away && spent.deaths < self.deaths {
                actions.push(Action::Dies(process));
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Attaches(process) => {
                system.expired &= !(1 << process);
                system.at[process] = At::Attached;
            }
            Action::Leaves(process) => {
                system.expired &= !(1 << process);
                system.at[process] = At::Away;
            }
            Action::BeginsToRead(process) => system.at[process] = At::Reading,
            Action::EndsReading(process) => system.at[process] = At::Attached,
            Action::TakesTheWriterLock(process) => {
                assert!(system.writer_lock.is_none(), "the writer lock is held by one at a time");
                system.writer_lock = Some(process);
                system.at[process] = At::HoldsTheWriterLock;
            }
            Action::TakesTheWriterLockToRecover(process) => {
                assert!(system.writer_lock.is_none(), "the writer lock is held by one at a time");
                system.writer_lock = Some(process);
            }
            Action::Looks(process) => {
                if self.sends_the_writer_away(&system, process) {
                    system.writer_lock = None;
                    system.at[process] = At::Attached;
                } else {
                    system.at[process] = At::Allowed;
                }
            }
            Action::Commits(process) => {
                system.writer_lock = None;
                system.at[process] = At::Attached;
            }
            Action::SetsTheFlag(_) => system.flag = true,
            Action::FindsTheFlag(process) => {
                system.recovery_lock = Some(process);
                system.at[process] = At::ToRecover;
            }
            Action::BeginsRecovery(process) => {
                if !self.protocol.the_flag_is_kept_until_recovery_ends {
                    system.flag = false;
                }
                system.at[process] = At::Recovering;
            }
            Action::EndsRecovery(process) => {
                // The generation is raised: every process attached, whatever it is doing there, is expired.
                for other in (0..PROCESSES).filter(|other| *other != process) {
                    let attached =
                        matches!(system.at[other], At::Attached | At::Reading | At::HoldsTheWriterLock | At::Allowed);
                    system.expired |= u8::from(attached) << other;
                }
                system.flag = false;
                system.recovery_lock = None;
                if system.writer_lock == Some(process) {
                    system.writer_lock = None;
                }
                system.expired &= !(1 << process);
                system.at[process] = At::Attached;
            }
            Action::Dies(process) => {
                if system.recovery_lock == Some(process) {
                    system.recovery_lock = None;
                }
                if system.writer_lock == Some(process) {
                    system.writer_lock = None;
                }
                system.expired &= !(1 << process);
                system.at[process] = At::Away;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, _: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Attaches(_) => ghost.misattached |= !ghost.whole,
            Action::BeginsToRead(process) => {
                // A read begun while a recovery is part-way, or after one died part-way, is of what it left; and
                // one begun under the flag is of a file that may give what was there before.
                ghost.touched &= !(1 << process);
                ghost.touched |= u8::from(!ghost.whole || before.flag) << process;
            }
            Action::EndsReading(process) => {
                let touched = ghost.touched & (1 << process) != 0;
                let refused = self.refuses_the_read(before, process);
                ghost.misread |= touched && !refused;
                ghost.seen.a_read_refused |= touched && refused;
                ghost.touched &= !(1 << process);
            }
            Action::Looks(process) => {
                let sent_away = self.sends_the_writer_away(before, process);
                ghost.seen.a_writer_sent_away |= sent_away && before.is_expired(process);
            }
            Action::Commits(process) => {
                ghost.miscommitted |= before.is_expired(process) || !ghost.whole;
                ghost.seen.committed_after_recovery |= ghost.seen.recovered;
            }
            // A sync has been found to have failed: every read under way is touched.
            Action::SetsTheFlag(_) => ghost.touched |= before.reading(),
            Action::BeginsRecovery(_) => {
                ghost.whole = false;
                ghost.touched |= before.reading();
            }
            Action::EndsRecovery(process) => {
                ghost.whole = true;
                let idle = |other: usize| other != process && before.at[other] == At::Attached;
                ghost.seen.recovered_past_the_idle |= (0..PROCESSES).any(idle);
                ghost.seen.recovered_after_a_death |= ghost.seen.died_recovering;
                ghost.seen.died_recovering = false;
                ghost.seen.recovered = true;
            }
            Action::Dies(process) => {
                ghost.seen.died_recovering |= before.at[process] == At::Recovering;
                ghost.touched &= !(1 << process);
            }
            Action::Leaves(_)
            | Action::TakesTheWriterLock(_)
            | Action::TakesTheWriterLockToRecover(_)
            | Action::FindsTheFlag(_) => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Attaches(_) => spent.attaches += 1,
            Action::BeginsToRead(_) => spent.reads += 1,
            Action::TakesTheWriterLock(_) => spent.commits += 1,
            Action::SetsTheFlag(_) => spent.failed_syncs += 1,
            Action::Dies(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{At, State};

    /// A read that is given was of a state no recovery had its hands on while the read ran, and under which no
    /// sync was found to have failed.
    pub fn a_read_given_saw_one_state(state: &State) -> bool {
        !state.ghost.misread
    }

    /// A commit is made by a process attached under the generation in force, to a state no recovery is part-way
    /// through.
    pub fn a_commit_is_made_to_what_its_writer_attached_to(state: &State) -> bool {
        !state.ghost.miscommitted
    }

    /// A process attaches to a state a recovery finished, not to one a recovery began on and left.
    pub fn what_is_attached_to_was_recovered(state: &State) -> bool {
        !state.ghost.misattached
    }

    /// While the state is part-way through a recovery, no process is about to commit to it.
    pub fn no_commit_is_under_way_during_recovery(state: &State) -> bool {
        state.ghost.whole || !state.system.at.contains(&At::Allowed)
    }

    /// Nothing is under way: no process reads, commits or recovers.
    pub fn at_rest(state: &State) -> bool {
        state.system.at.iter().all(|at| matches!(at, At::Away | At::Attached))
    }

    /// The flag is clear and the state is whole: no failed sync is unanswered, and no recovery was left part-way.
    pub fn nothing_is_left_to_recover(state: &State) -> bool {
        !state.system.flag && state.ghost.whole
    }

    /// A read that a recovery had touched was refused.
    pub fn a_read_is_refused(state: &State) -> bool {
        state.ghost.seen.a_read_refused
    }

    /// A writer that waited for the lock while a recovery ran was sent away when it looked.
    pub fn a_writer_is_sent_away(state: &State) -> bool {
        state.ghost.seen.a_writer_sent_away
    }

    /// A recovery ended with a process still attached and idle that was attached before it.
    pub fn recovery_does_not_wait_for_the_idle(state: &State) -> bool {
        state.ghost.seen.recovered_past_the_idle
    }

    /// A recovery ended after another process had died in one.
    pub fn a_recovery_follows_a_death_in_recovery(state: &State) -> bool {
        state.ghost.seen.recovered_after_a_death
    }

    /// A commit was made after a recovery.
    pub fn a_commit_follows_a_recovery(state: &State) -> bool {
        state.ghost.seen.committed_after_recovery
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Poisoned, Protocol};
    use crate::explore::{Check, Finding};

    fn check(model: &Poisoned) -> Check<'_, Poisoned> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(8_000_000)
            .always("a read given saw one state", holds::a_read_given_saw_one_state)
            .always(
                "a commit is made to what its writer attached to",
                holds::a_commit_is_made_to_what_its_writer_attached_to,
            )
            .always("no commit is under way during recovery", holds::no_commit_is_under_way_during_recovery)
            .always("what is attached to was recovered", holds::what_is_attached_to_was_recovered)
            .ends("nothing is left to recover", holds::nothing_is_left_to_recover)
    }

    /// The property a run broke and how it got there, or what else the run found.
    fn broken(model: &Poisoned) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("poison: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("poison:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Poisoned =
        Poisoned { protocol: Protocol::DESIGN, attaches: 5, reads: 3, commits: 3, failed_syncs: 2, deaths: 2 };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Poisoned {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Poisoned { protocol, ..RUN }
    }

    // holds: poison.recovers-with-processes-attached
    #[test]
    fn a_recovery_with_processes_attached_expires_them_and_harms_none() {
        let report = check(&RUN)
            .sometimes("a read is refused", holds::a_read_is_refused)
            .sometimes("a writer is sent away", holds::a_writer_is_sent_away)
            .sometimes("recovery does not wait for the idle", holds::recovery_does_not_wait_for_the_idle)
            .sometimes("a recovery follows a death in recovery", holds::a_recovery_follows_a_death_in_recovery)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .run();
        report.assert_holds();
        eprintln!("poison: {} states, depth {}", report.states, report.depth);
    }

    /// A writer has looked and been allowed. The flag is then set, another process finds it and begins recovery
    /// without waiting for the writer lock, and the writer is about to commit into the middle of it.
    #[test]
    fn a_recovery_that_does_not_take_the_writer_lock_has_a_commit_land_in_it() {
        let model = without(|rules| rules.recovery_takes_the_writer_lock = false);
        assert_eq!(broken(&model), "no commit is under way during recovery");
    }

    /// The flag is cleared as recovery begins. A read that began under the flag ends inside the recovery, with
    /// the flag gone and the generation not yet raised, and is given.
    #[test]
    fn a_flag_cleared_as_recovery_begins_leaves_the_recovery_itself_uncovered() {
        let model = without(|rules| rules.the_flag_is_kept_until_recovery_ends = false);
        assert_eq!(broken(&model), "a read given saw one state");
    }

    /// A sync fails while nobody has yet come to recover. A read begins and ends in between, and is given a file
    /// that may hold a page as it was before.
    #[test]
    fn a_read_that_does_not_check_the_flag_is_given_between_the_failure_and_the_recovery() {
        let model = without(|rules| rules.a_read_ends_by_checking_the_flag = false);
        assert_eq!(broken(&model), "a read given saw one state");
    }

    #[test]
    fn a_read_that_does_not_check_as_it_ends_is_given_what_a_recovery_touched() {
        let model = without(|rules| rules.a_read_ends_by_checking_the_generation = false);
        assert_eq!(broken(&model), "a read given saw one state");
    }

    /// A recovery dies part-way and the system lets its locks go. A writer takes the writer lock and, not
    /// looking, is about to commit to a state half recovered.
    #[test]
    fn a_writer_that_does_not_look_commits_to_what_a_dead_recovery_left() {
        let model = without(|rules| rules.a_writer_checks_under_the_writer_lock = false);
        assert_eq!(broken(&model), "no commit is under way during recovery");
    }
}
