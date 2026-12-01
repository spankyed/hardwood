//! Opening: which process recovers, and which joins the ones already there.
//!
//! `docs/design.md` has no boot id. Whether the machine has restarted since the database was last open is asked of
//! locks, which a restart leaves none of: if a process that has the database open is still there, the machine has
//! not restarted and the shared state can be trusted; if none is, it cannot, and the opener recovers.
//!
//! Each process that has the database open holds a lock of its own, exclusively, for as long as it does. An opener
//! asks whether anyone is there by trying each of those locks shared. Being refused one means an exclusive holder,
//! and only a process that has the database open is ever that.
//!
//! What the model is for is the order in which the opener takes and lets go of the recovery lock and its own:
//!
//! - **The opener asks while it holds the recovery lock.** One that asked without it could find nobody while
//!   another, that had also found nobody, was about to recover or had just done so.
//! - **It keeps the recovery lock until it holds its own lock**, whether it recovered or was refused. Between
//!   letting the one go and taking the other it holds nothing that says it is there, and another opener finds
//!   nobody and recovers under it.
//! - **It takes its own lock last**, once it has recovered or been refused. Two openers that each held their own
//!   from the start would each be what the other found: neither has the database open, and one of them joins.
//! - **A process holds its own lock for as long as it is open.**
//! - **Asking takes nothing that another asker could be refused by.** The design once asked by trying to take one
//!   lock exclusively that every open process held shared. An opener that found nobody then held that lock, and one
//!   that was refused could not tell it from a lock held shared.
//!
//! The last of those matters only because a lock can outlive its holder. A process can die at any step, and when
//! it does its locks are not gone at once: each is let go later, on its own, in no order (`crates/probes` shows
//! why, in `os.lock-unlock`). A process that dies holding two locks therefore passes through holding either one
//! alone, which no live process does. The machine can also restart at any time, and then nothing is held.
//!
//! A recovery that has begun and not ended leaves the shared state as untrustworthy as a restart does: it is what
//! rewrites it.
//!
//! An asker holds each lock it is given, shared, for the moment it takes to try it, and can die in that moment, so
//! the dead hold shared locks too. They refuse no other asker. What they can do is keep a process waiting that
//! wants its own lock, and the model has a process's file as one it uses again each time it opens, so that the wait
//! is there to be found. The design makes a new file for each open, which has no such wait.
//!
//! **Whether an opener gets in.** A run in which opens are not counted ([`Opening::opens_for_ever`]) is asked
//! whether a process that begins to open is open at some time. It is, if a lock that is waited for is given to
//! each that waits; and with locks that promise a waiter nothing it can wait for ever, which a test shows.
//!
//! What it leaves out: recovery because of the poison flag, which runs with processes open and is told to them by
//! the flag, and everything recovery does, which is `journal.rs`.

use crate::explore::{Parted, Whole};

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// An opener asks whether anyone is there while it holds the recovery lock. Without this it takes the recovery
    /// lock only once it has found nobody, to recover under.
    pub asked_under_the_recovery_lock: bool,
    /// An opener that was refused keeps the recovery lock until it holds its own.
    pub kept_until_its_own_by_one_refused: bool,
    /// An opener that recovered keeps the recovery lock until it holds its own.
    pub kept_until_its_own_by_one_that_recovered: bool,
    /// A process takes its own lock once it has recovered or been refused, and not when it begins to open.
    pub its_own_lock_taken_last: bool,
    /// A process holds its own lock for as long as it is open.
    pub its_own_lock_held_while_open: bool,
    /// Asking takes no lock that another asker would be refused by. Without this, an opener that finds nobody
    /// holds, from then until it has its own lock, a lock that the next asker cannot tell from an open process's:
    /// the liveness lock taken exclusively, as the design first had it.
    pub asking_takes_nothing: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        asked_under_the_recovery_lock: true,
        kept_until_its_own_by_one_refused: true,
        kept_until_its_own_by_one_that_recovered: true,
        its_own_lock_taken_last: true,
        its_own_lock_held_while_open: true,
        asking_takes_nothing: true,
    };
}

/// [`PROCESSES`] processes that open and close one database, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Opening {
    /// The rules in force.
    pub protocol: Protocol,
    /// Whether a dead process's locks are let go later, each on its own, or all at once as it dies. They linger on
    /// every system the kernel runs on; the other is here to show which rules are needed only because they do.
    pub locks_linger: bool,
    /// Opens begun, by all the processes together.
    pub opens: u8,
    /// Processes that die, at any step of opening or while open.
    pub deaths: u8,
    /// Restarts of the machine, which every process dies in.
    pub restarts: u8,
    /// Opens are not counted: processes open and close for ever, with the deaths and restarts the run has. Such
    /// a run can be asked what comes at some time, that a process which begins to open is open.
    pub opens_for_ever: bool,
}

/// How many processes there are.
pub const PROCESSES: usize = 3;

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum At {
    /// It does not have the database open and is not opening it.
    Away,
    /// It has begun to open.
    Opening,
    /// It is asking whether anyone is there, and holds this process's lock shared, having been given it; or none,
    /// between one try and the next.
    Asking(Option<usize>),
    /// It asked, and found nobody.
    Alone,
    /// It is recovering.
    Recovering,
    /// It has recovered.
    Recovered,
    /// It asked, and was refused: somebody is there.
    Refused,
    /// It has recovered or been refused, holds its own lock, and is about to be open.
    Joined,
    /// It has the database open, and reads and writes it.
    Open,
}

/// Who holds a lock that one holder has at a time.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Held {
    ByNobody,
    By(usize),
    /// By a process that is dead, until the system lets it go.
    ByTheDead,
}

/// One thing that can happen. The number is the process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It begins to open the database.
    Begins(usize),
    /// It takes the recovery lock, which it has waited for.
    TakesTheRecoveryLock(usize),
    /// It begins to ask whether anyone is there, and is at the moment where it holds the second process's lock
    /// shared, or holds none.
    Tries(usize, Option<usize>),
    /// It has tried every lock, and has found nobody or been refused one.
    Asks(usize),
    /// It begins recovery: from here until recovery ends, the shared state is not to be trusted.
    BeginsRecovery(usize),
    /// It ends recovery.
    EndsRecovery(usize),
    /// It lets the recovery lock go.
    LetsTheRecoveryLockGo(usize),
    /// It takes its own lock.
    TakesItsOwnLock(usize),
    /// It is open, having let go of the recovery lock if it still held it.
    Opens(usize),
    /// It closes the database, unlocking what it holds.
    Closes(usize),
    /// It dies. What it held is held by the dead, or gone, as [`Opening::locks_linger`] says.
    Dies(usize),
    /// The system lets go of the recovery lock a dead process held.
    TheRecoveryLockOfTheDeadGoes,
    /// The system lets go of the lock of its own that this process held when it died.
    AnOwnLockOfTheDeadGoes(usize),
    /// The system lets go of a lock that a dead asker held shared, which was this process's.
    ATryOfTheDeadGoes(usize),
    /// The system lets go of the lock a dead process held from having asked and found nobody.
    TheAskersLockOfTheDeadGoes,
    /// The machine restarts.
    Restarts,
}

impl Action {
    /// The process whose step it is, if it is one a process takes: dying is not.
    #[must_use]
    pub fn process(&self) -> Option<usize> {
        match *self {
            Action::Begins(process)
            | Action::TakesTheRecoveryLock(process)
            | Action::Tries(process, _)
            | Action::Asks(process)
            | Action::BeginsRecovery(process)
            | Action::EndsRecovery(process)
            | Action::LetsTheRecoveryLockGo(process)
            | Action::TakesItsOwnLock(process)
            | Action::Opens(process)
            | Action::Closes(process) => Some(process),
            Action::Dies(_)
            | Action::TheRecoveryLockOfTheDeadGoes
            | Action::AnOwnLockOfTheDeadGoes(_)
            | Action::ATryOfTheDeadGoes(_)
            | Action::TheAskersLockOfTheDeadGoes
            | Action::Restarts => None,
        }
    }

    /// Whether it is this process being given a lock it waits for: the recovery lock, or its own.
    #[must_use]
    pub fn gives_a_lock_to(&self, process: usize) -> bool {
        matches!(*self, Action::TakesTheRecoveryLock(to) | Action::TakesItsOwnLock(to) if to == process)
    }

    /// Whether it is the system letting go of a lock the dead held.
    #[must_use]
    pub fn is_a_lock_of_the_dead_going(&self) -> bool {
        matches!(
            self,
            Action::TheRecoveryLockOfTheDeadGoes
                | Action::AnOwnLockOfTheDeadGoes(_)
                | Action::ATryOfTheDeadGoes(_)
                | Action::TheAskersLockOfTheDeadGoes
        )
    }
}

/// What the processes and the locks hold: everything a step can read.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    at: [At; PROCESSES],
    recovery_lock: Held,
    /// Which processes hold their own locks, a bit each, and which of those locks a dead process still holds, as
    /// it did when it died.
    own: u8,
    own_of_the_dead: u8,
    /// How many dead askers hold each process's lock shared.
    tries_of_the_dead: [u8; PROCESSES],
    /// The lock an opener holds from finding nobody until it has its own, where asking takes one.
    askers: Held,
}

/// What the checks keep. No process can know any of it: whether the machine has restarted is what the locks are
/// asked for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The shared state is what the last recovery left and the processes since have kept: the machine has not
    /// restarted since a recovery ended, and no recovery is part-way.
    whole: bool,
    seen: Seen,
}

/// How much of what a run may do has been done.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    opens: u8,
    deaths: u8,
    restarts: u8,
}

/// The three together, which a check is given.
pub type State = Whole<System, Ghost, Spent>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    /// A process died in recovery, and none has recovered since.
    died_recovering: bool,
    /// A recovery ended after another process had died in one.
    recovered_after_a_death_in_recovery: bool,
    /// The machine has restarted, and no recovery has ended since.
    restarted: bool,
    /// A recovery ended after a restart.
    recovered_after_a_restart: bool,
    /// An opener was refused when the only own locks held were the dead's.
    refused_by_the_dead: bool,
    /// The recovery lock of a dead process went while its own lock was still held, and the other way round.
    recovery_lock_went_first: bool,
    own_lock_went_first: bool,
    /// A process took its own lock having waited for a dead asker's shared lock on it to go.
    waited_for_a_try_of_the_dead: bool,
    /// Processes whose own lock a dead asker holds shared while they want it, a bit each.
    waiting: u8,
    /// The first process, since it began to open, has wanted the recovery lock while another held it, alive or
    /// dead; and it has been open after that.
    first_waited: bool,
    first_opened_after_waiting: bool,
}

impl System {
    fn holds_the_recovery_lock(&self, process: usize) -> bool {
        self.recovery_lock == Held::By(process)
    }

    fn holds_its_own_lock(&self, process: usize) -> bool {
        self.own & (1 << process) != 0
    }

    /// The lock asking takes, where it takes one, is held by another, alive or dead.
    fn asked_with_by_another(&self, process: usize) -> bool {
        self.askers != Held::ByNobody && self.askers != Held::By(process)
    }

    /// A process's own lock is held exclusively, by it or by the dead.
    fn exclusively(&self, process: usize) -> bool {
        (self.own | self.own_of_the_dead) & (1 << process) != 0
    }

    /// A process's own lock is held shared, by an asker that lives or by a dead one.
    fn shared(&self, process: usize) -> bool {
        self.tries_of_the_dead[process] > 0 || self.at.contains(&At::Asking(Some(process)))
    }

    /// What an asker finds: some lock it tries is refused it. The dead's count as anyone's do, and its own lock,
    /// if the dead hold it from the last time it was open, counts with the rest.
    fn somebody_but(&self, process: usize) -> bool {
        self.own & !(1 << process) != 0 || self.own_of_the_dead != 0 || self.asked_with_by_another(process)
    }
}

impl Opening {
    /// A process that has begun to open has taken what it takes before it asks, and asks next.
    fn asks_now(&self, state: &System, process: usize) -> bool {
        let rules = self.protocol;
        let its_own = rules.its_own_lock_taken_last || state.holds_its_own_lock(process);
        let the_recovery_lock = !rules.asked_under_the_recovery_lock || state.holds_the_recovery_lock(process);
        its_own && the_recovery_lock
    }

    /// What a process does next, if it can do it now.
    fn next(&self, state: &System, spent: &Spent, process: usize) -> Option<Action> {
        let rules = self.protocol;
        let holds = state.holds_the_recovery_lock(process);
        let the_recovery_lock =
            || (state.recovery_lock == Held::ByNobody).then_some(Action::TakesTheRecoveryLock(process));
        // Where asking takes a lock, a process that wants to say it is there waits for that lock to be let go:
        // shared waits for exclusive.
        // And it waits for its own lock while anyone holds that in either way: the dead, from the last time it was
        // open, or an asker that was given it shared.
        let free = !state.asked_with_by_another(process) && !state.exclusively(process) && !state.shared(process);
        let its_own = || free.then_some(Action::TakesItsOwnLock(process));
        match state.at[process] {
            At::Away => (spent.opens < self.opens || self.opens_for_ever).then_some(Action::Begins(process)),
            At::Opening if !rules.its_own_lock_taken_last && !state.holds_its_own_lock(process) => its_own(),
            At::Opening if rules.asked_under_the_recovery_lock && !holds => the_recovery_lock(),
            // Which lock it holds at the moment is a choice, and `actions` gives each.
            At::Opening => None,
            At::Asking(_) => Some(Action::Asks(process)),
            // Recovery is under the recovery lock, whenever it was taken.
            At::Alone if !holds => the_recovery_lock(),
            At::Alone => Some(Action::BeginsRecovery(process)),
            At::Recovering => Some(Action::EndsRecovery(process)),
            At::Recovered if holds && !rules.kept_until_its_own_by_one_that_recovered => {
                Some(Action::LetsTheRecoveryLockGo(process))
            }
            At::Refused if holds && !rules.kept_until_its_own_by_one_refused => {
                Some(Action::LetsTheRecoveryLockGo(process))
            }
            At::Recovered | At::Refused if !rules.its_own_lock_held_while_open => Some(Action::Opens(process)),
            At::Recovered | At::Refused if state.holds_its_own_lock(process) => Some(Action::Opens(process)),
            At::Recovered | At::Refused => its_own(),
            At::Joined => Some(Action::Opens(process)),
            At::Open => Some(Action::Closes(process)),
        }
    }
}

impl Parted for Opening {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            at: [At::Away; PROCESSES],
            recovery_lock: Held::ByNobody,
            own: 0,
            own_of_the_dead: 0,
            tries_of_the_dead: [0; PROCESSES],
            askers: Held::ByNobody,
        };
        // A database that has never been opened is to be made, which is the first recovery: it is not whole.
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, state: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for process in 0..PROCESSES {
            actions.extend(self.next(state, spent, process));
            if state.at[process] == At::Opening && self.asks_now(state, process) {
                // It is given, shared, any lock that nobody holds exclusively, its own among them.
                let given = (0..PROCESSES).filter(|other| !state.exclusively(*other));
                actions.push(Action::Tries(process, None));
                actions.extend(given.map(|other| Action::Tries(process, Some(other))));
            }
            if state.at[process] != At::Away && spent.deaths < self.deaths {
                actions.push(Action::Dies(process));
            }
        }
        if state.recovery_lock == Held::ByTheDead {
            actions.push(Action::TheRecoveryLockOfTheDeadGoes);
        }
        for process in 0..PROCESSES {
            if state.own_of_the_dead & (1 << process) != 0 {
                actions.push(Action::AnOwnLockOfTheDeadGoes(process));
            }
            if state.tries_of_the_dead[process] > 0 {
                actions.push(Action::ATryOfTheDeadGoes(process));
            }
        }
        if state.askers == Held::ByTheDead {
            actions.push(Action::TheAskersLockOfTheDeadGoes);
        }
        // The machine may restart whenever a restart is left to it: whether one would change anything is not for
        // what makes it happen to know.
        if spent.restarts < self.restarts {
            actions.push(Action::Restarts);
        }
        actions
    }

    fn step(&self, state: &System, action: &Action) -> System {
        let mut state = state.clone();
        match *action {
            Action::Begins(process) => state.at[process] = At::Opening,
            Action::TakesTheRecoveryLock(process) => {
                assert_eq!(state.recovery_lock, Held::ByNobody, "the recovery lock is held by one at a time");
                state.recovery_lock = Held::By(process);
            }
            Action::Tries(process, given) => state.at[process] = At::Asking(given),
            Action::Asks(process) => {
                if state.somebody_but(process) {
                    state.at[process] = At::Refused;
                } else {
                    if !self.protocol.asking_takes_nothing {
                        state.askers = Held::By(process);
                    }
                    state.at[process] = At::Alone;
                }
            }
            Action::BeginsRecovery(process) => state.at[process] = At::Recovering,
            Action::EndsRecovery(process) => state.at[process] = At::Recovered,
            Action::LetsTheRecoveryLockGo(process) => {
                assert!(state.holds_the_recovery_lock(process));
                state.recovery_lock = Held::ByNobody;
            }
            Action::TakesItsOwnLock(process) => {
                state.own |= 1 << process;
                // The lock it asked with is let go for its own: exclusive for shared, as the design first had it.
                if state.askers == Held::By(process) {
                    state.askers = Held::ByNobody;
                }
                if state.at[process] != At::Opening {
                    state.at[process] = At::Joined;
                }
            }
            Action::Opens(process) => {
                if state.holds_the_recovery_lock(process) {
                    state.recovery_lock = Held::ByNobody;
                }
                if state.askers == Held::By(process) {
                    state.askers = Held::ByNobody;
                }
                state.at[process] = At::Open;
            }
            Action::Closes(process) => {
                // Unlocked, and so gone at once.
                state.own &= !(1 << process);
                state.at[process] = At::Away;
            }
            Action::Dies(process) => {
                let linger = self.locks_linger;
                if state.holds_the_recovery_lock(process) {
                    state.recovery_lock = if linger { Held::ByTheDead } else { Held::ByNobody };
                }
                if state.askers == Held::By(process) {
                    state.askers = if linger { Held::ByTheDead } else { Held::ByNobody };
                }
                if state.holds_its_own_lock(process) {
                    state.own &= !(1 << process);
                    state.own_of_the_dead |= u8::from(linger) << process;
                }
                if let At::Asking(Some(given)) = state.at[process] {
                    state.tries_of_the_dead[given] += u8::from(linger);
                }
                state.at[process] = At::Away;
            }
            Action::TheRecoveryLockOfTheDeadGoes => state.recovery_lock = Held::ByNobody,
            Action::AnOwnLockOfTheDeadGoes(process) => state.own_of_the_dead &= !(1 << process),
            Action::ATryOfTheDeadGoes(process) => state.tries_of_the_dead[process] -= 1,
            Action::TheAskersLockOfTheDeadGoes => state.askers = Held::ByNobody,
            Action::Restarts => {
                state.at = [At::Away; PROCESSES];
                state.recovery_lock = Held::ByNobody;
                state.own = 0;
                state.own_of_the_dead = 0;
                state.tries_of_the_dead = [0; PROCESSES];
                state.askers = Held::ByNobody;
            }
        }
        state
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        let seen = &mut ghost.seen;
        match *action {
            Action::Asks(process) => {
                let refused = after.at[process] == At::Refused;
                seen.refused_by_the_dead |= refused && before.own & !(1 << process) == 0 && before.own_of_the_dead != 0;
            }
            Action::BeginsRecovery(_) => ghost.whole = false,
            Action::EndsRecovery(_) => {
                ghost.whole = true;
                seen.recovered_after_a_death_in_recovery |= seen.died_recovering;
                seen.recovered_after_a_restart |= seen.restarted;
                seen.died_recovering = false;
                seen.restarted = false;
            }
            Action::TakesItsOwnLock(process) => {
                seen.waited_for_a_try_of_the_dead |= seen.waiting & (1 << process) != 0;
                seen.waiting &= !(1 << process);
            }
            Action::Dies(process) => {
                seen.died_recovering |= before.at[process] == At::Recovering;
                seen.waiting &= !(1 << process);
            }
            Action::TheRecoveryLockOfTheDeadGoes => seen.recovery_lock_went_first |= before.own_of_the_dead != 0,
            Action::AnOwnLockOfTheDeadGoes(_) => {
                seen.own_lock_went_first |= before.recovery_lock == Held::ByTheDead;
            }
            Action::Restarts => {
                seen.died_recovering |= before.at.contains(&At::Recovering);
                seen.restarted = true;
                seen.waiting = 0;
                ghost.whole = false;
            }
            _ => {}
        }
        for process in 0..PROCESSES {
            let wants = matches!(after.at[process], At::Recovered | At::Refused) && !after.holds_its_own_lock(process);
            if wants && after.tries_of_the_dead[process] > 0 {
                ghost.seen.waiting |= 1 << process;
            }
        }
        // Whether the first process is kept from the recovery lock, and whether it gets in after being kept.
        let wants = after.at[0] == At::Opening && !after.holds_the_recovery_lock(0);
        ghost.seen.first_waited |= wants && after.recovery_lock != Held::ByNobody;
        match *action {
            Action::Opens(0) => {
                ghost.seen.first_opened_after_waiting |= ghost.seen.first_waited;
                ghost.seen.first_waited = false;
            }
            Action::Dies(0) | Action::Restarts => ghost.seen.first_waited = false,
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Begins(_) => spent.opens += u8::from(!self.opens_for_ever),
            Action::Dies(_) => spent.deaths += 1,
            Action::Restarts => spent.restarts += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{At, Held, State};

    /// While a process recovers, no other has the database open and no other recovers.
    pub fn recovery_runs_alone(state: &State) -> bool {
        let recovering = state.system.at.iter().filter(|at| **at == At::Recovering).count();
        recovering == 0 || (recovering == 1 && !state.system.at.contains(&At::Open))
    }

    /// A process that has the database open has one a recovery finished, on a machine that has not restarted
    /// since.
    pub fn what_is_open_was_recovered(state: &State) -> bool {
        state.ghost.whole || !state.system.at.contains(&At::Open)
    }

    /// No process is part-way through opening, and none is left with the database open.
    pub fn nobody_is_left_part_way(state: &State) -> bool {
        state.system.at.iter().all(|at| *at == At::Away)
    }

    /// The dead hold nothing: every lock a dead process held has been let go.
    pub fn the_dead_hold_nothing(state: &State) -> bool {
        let system = &state.system;
        system.recovery_lock == Held::ByNobody
            && system.own_of_the_dead == 0
            && system.tries_of_the_dead == [0; super::PROCESSES]
            && system.askers == Held::ByNobody
    }

    /// Two processes have the database open at once.
    pub fn two_are_open(state: &State) -> bool {
        state.system.at.iter().filter(|at| **at == At::Open).count() >= 2
    }

    /// A recovery ended after another process had died in one.
    pub fn a_recovery_follows_a_death_in_recovery(state: &State) -> bool {
        state.ghost.seen.recovered_after_a_death_in_recovery
    }

    /// A recovery ended after the machine had restarted.
    pub fn a_recovery_follows_a_restart(state: &State) -> bool {
        state.ghost.seen.recovered_after_a_restart
    }

    /// An opener was refused by a lock that only the dead still held: whoever had the database open was gone.
    pub fn an_opener_is_refused_by_the_dead(state: &State) -> bool {
        state.ghost.seen.refused_by_the_dead
    }

    /// A dead process's recovery lock was let go while its own lock was still held.
    pub fn the_recovery_lock_of_the_dead_goes_first(state: &State) -> bool {
        state.ghost.seen.recovery_lock_went_first
    }

    /// A dead process's own lock was let go while its recovery lock was still held.
    pub fn an_own_lock_of_the_dead_goes_first(state: &State) -> bool {
        state.ghost.seen.own_lock_went_first
    }

    /// An asker died holding a lock it had been given shared, and another asked while the dead still held it.
    pub fn an_opener_asks_past_a_try_of_the_dead(state: &State) -> bool {
        state.system.tries_of_the_dead != [0; super::PROCESSES]
            && state.system.at.iter().any(|at| matches!(at, At::Asking(_)))
    }

    /// A process took its own lock after waiting for a dead asker's shared lock on it to go.
    pub fn a_process_waits_for_a_try_of_the_dead(state: &State) -> bool {
        state.ghost.seen.waited_for_a_try_of_the_dead
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Opening, Protocol};
    use crate::explore::{Check, Finding};

    fn check(model: &Opening) -> Check<'_, Opening> {
        Check::new(model)
            .may_end(|_| true)
            .ends("nobody is left part-way", holds::nobody_is_left_part_way)
            .ends("the dead hold nothing", holds::the_dead_hold_nothing)
            .limit(8_000_000)
            .always("recovery runs alone", holds::recovery_runs_alone)
            .always("what is open was recovered", holds::what_is_open_was_recovered)
    }

    /// The property a run broke and how it got there, or what else the run found.
    fn broken(model: &Opening) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("session: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("session:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Opening = Opening {
        protocol: Protocol::DESIGN,
        locks_linger: true,
        opens: 7,
        deaths: 3,
        restarts: 2,
        opens_for_ever: false,
    };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Opening {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Opening { protocol, ..RUN }
    }

    // holds: open.recovers-or-joins
    #[test]
    fn a_process_opens_what_a_recovery_finished_and_recovery_runs_alone() {
        let report = check(&RUN)
            .sometimes("two are open", holds::two_are_open)
            .sometimes("a recovery follows a death in recovery", holds::a_recovery_follows_a_death_in_recovery)
            .sometimes("a recovery follows a restart", holds::a_recovery_follows_a_restart)
            .sometimes("an opener is refused by the dead", holds::an_opener_is_refused_by_the_dead)
            .sometimes("the recovery lock of the dead goes first", holds::the_recovery_lock_of_the_dead_goes_first)
            .sometimes("an own lock of the dead goes first", holds::an_own_lock_of_the_dead_goes_first)
            .sometimes("an opener asks past a try of the dead", holds::an_opener_asks_past_a_try_of_the_dead)
            .sometimes("a process waits for a try of the dead", holds::a_process_waits_for_a_try_of_the_dead)
            .run();
        report.assert_holds();
        eprintln!("session: opening: {} states, depth {}", report.states, report.depth);
    }

    /// Two openers each find nobody. One recovers and is open; the other then recovers under it.
    #[test]
    fn openers_that_ask_without_the_recovery_lock_recover_one_under_the_other() {
        let model = without(|rules| rules.asked_under_the_recovery_lock = false);
        assert_eq!(broken(&model), "recovery runs alone");
    }

    /// The one that refused it goes, another opener finds nobody and begins recovery, and the first takes its own
    /// lock and is open.
    #[test]
    fn one_refused_that_lets_the_recovery_lock_go_early_has_recovery_run_under_it() {
        let model = without(|rules| rules.kept_until_its_own_by_one_refused = false);
        assert_eq!(broken(&model), "recovery runs alone");
    }

    /// It recovered, and before it holds its own lock another opener finds nobody and begins recovery.
    #[test]
    fn one_that_recovered_and_lets_the_recovery_lock_go_early_has_recovery_run_under_it() {
        let model = without(|rules| rules.kept_until_its_own_by_one_that_recovered = false);
        assert_eq!(broken(&model), "recovery runs alone");
    }

    #[test]
    fn a_process_open_without_its_own_lock_has_recovery_run_under_it() {
        let model = without(|rules| rules.its_own_lock_held_while_open = false);
        assert_eq!(broken(&model), "recovery runs alone");
    }

    /// Two openers each take their own lock as they begin. The one that has the recovery lock asks, is refused by
    /// the other's, and joins a database nobody has recovered.
    #[test]
    fn openers_that_take_their_own_locks_first_are_each_taken_for_a_process_that_is_open() {
        let model = without(|rules| rules.its_own_lock_taken_last = false);
        assert_eq!(broken(&model), "what is open was recovered");
    }

    /// The design as it first was. An opener finds nobody, holds the liveness lock exclusively, and dies before it
    /// has recovered. Its recovery lock goes first; the next opener takes that, is refused the liveness lock, and
    /// joins as if a process that had the database open had refused it.
    #[test]
    fn an_asker_that_takes_a_lock_and_dies_is_taken_for_a_process_that_is_open() {
        let model = without(|rules| rules.asking_takes_nothing = false);
        assert_eq!(broken(&model), "what is open was recovered");
        // With locks that are gone when their holder is, that design holds: it is what the first model of this
        // showed, and why that was not enough.
        check(&Opening { locks_linger: false, ..model }).run().assert_holds();
    }

    /// Processes that open and close for ever, with three deaths and two restarts among them.
    const FOR_EVER: Opening = Opening { opens_for_ever: true, ..RUN };

    /// The first process has begun to open and is not yet open.
    fn opening(state: &super::State) -> bool {
        !matches!(state.system.at[0], super::At::Away | super::At::Open)
    }

    /// It is open, or it is gone: it died, or the machine restarted under it.
    fn open_or_gone(state: &super::State) -> bool {
        matches!(state.system.at[0], super::At::Away | super::At::Open)
    }

    /// Whether a process that begins to open, and does not die, is open at some time. Every run asked about is
    /// one in which each process is run while it has a step that is not waiting for a lock, and the system lets
    /// go of what the dead held. `locks` says what is asked of the locks themselves.
    fn opens(model: &Opening, locks: Locks) -> Check<'_, Opening> {
        let mut check = Check::new(model).fair(super::Action::is_a_lock_of_the_dead_going);
        for process in 0..super::PROCESSES {
            check = check.fair(move |action| action.process() == Some(process) && !action.gives_a_lock_to(process));
            check = match locks {
                Locks::GivenToWhoeverAsksFirst => check.fair(move |action| action.gives_a_lock_to(process)),
                Locks::GivenToEachThatWaits => check.strongly_fair(move |action| action.gives_a_lock_to(process)),
            };
        }
        check.leads_to("a process that begins to open is open, or is gone", opening, open_or_gone).limit(12_000_000)
    }

    /// The first process wants the recovery lock.
    fn the_first_wants_the_recovery_lock(state: &super::State) -> bool {
        state.system.at[0] == super::At::Opening && !state.system.holds_the_recovery_lock(0)
    }

    /// What a lock promises one that waits for it.
    #[derive(Clone, Copy)]
    enum Locks {
        /// Nothing more than that it is given to somebody: one that finds it free every time it looks gets it,
        /// and one that keeps finding it taken again may wait for ever.
        GivenToWhoeverAsksFirst,
        /// One that waits is given it at some time, however often others take it in between.
        GivenToEachThatWaits,
    }

    // holds: open.every-opener-opens
    #[test]
    fn a_process_that_begins_to_open_is_open_if_a_lock_is_given_to_each_that_waits() {
        // The run is one in which an opener does wait, for each thing it can wait for, and gets in after.
        let held_by = |state: &super::State, by: fn(&super::Held) -> bool| {
            the_first_wants_the_recovery_lock(state) && by(&state.system.recovery_lock)
        };
        let report = opens(&FOR_EVER, Locks::GivenToEachThatWaits)
            .sometimes("an opener waits for the recovery lock while another holds it", move |state| {
                held_by(state, |held| matches!(held, super::Held::By(_)))
            })
            .sometimes("an opener waits while another recovers", |state| {
                the_first_wants_the_recovery_lock(state) && state.system.at.contains(&super::At::Recovering)
            })
            .sometimes("an opener waits for the recovery lock while the dead hold it", move |state| {
                held_by(state, |held| *held == super::Held::ByTheDead)
            })
            .sometimes("an opener that waited for the recovery lock is open", |state| {
                state.ghost.seen.first_opened_after_waiting
            })
            .sometimes("an opener waits for a dead asker's lock on its own, and takes it", |state| {
                state.ghost.seen.waited_for_a_try_of_the_dead
            })
            .run();
        report.assert_holds();
        eprintln!("session: opening for ever: {} states, depth {}", report.states, report.depth);
    }

    /// With locks that promise a waiter nothing, two processes that open and close in turn can keep a third from
    /// the recovery lock for ever: it is free now and then, and never when the third looks.
    #[test]
    fn a_lock_that_promises_a_waiter_nothing_can_keep_an_opener_waiting_for_ever() {
        let report = opens(&FOR_EVER, Locks::GivenToWhoeverAsksFirst).run();
        let Finding::Never { round, trace, .. } = &report.finding else { panic!("{report}") };
        eprintln!("session: kept waiting: after {} steps, round {} for ever", trace.steps.len(), round.len());
        assert!(!round.iter().any(|(action, _)| action.process() == Some(0)), "{round:?}");
        assert!(round.iter().any(|(action, _)| action.gives_a_lock_to(1) || action.gives_a_lock_to(2)), "{round:?}");
    }
}
