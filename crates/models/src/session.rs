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
//! What it leaves out: recovery because of the poison flag, which runs with processes open and is told to them by
//! the flag, and everything recovery does, which is `journal.rs`.

use crate::explore::Model;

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

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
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
    /// The shared state is what the last recovery left and the processes since have kept: the machine has not
    /// restarted since a recovery ended, and no recovery is part-way.
    whole: bool,
    opens: u8,
    deaths: u8,
    restarts: u8,
    seen: Seen,
}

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
}

impl State {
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
    fn asks_now(&self, state: &State, process: usize) -> bool {
        let rules = self.protocol;
        let its_own = rules.its_own_lock_taken_last || state.holds_its_own_lock(process);
        let the_recovery_lock = !rules.asked_under_the_recovery_lock || state.holds_the_recovery_lock(process);
        its_own && the_recovery_lock
    }

    /// What a process does next, if it can do it now.
    fn next(&self, state: &State, process: usize) -> Option<Action> {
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
            At::Away => (state.opens < self.opens).then_some(Action::Begins(process)),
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

impl Model for Opening {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            at: [At::Away; PROCESSES],
            recovery_lock: Held::ByNobody,
            own: 0,
            own_of_the_dead: 0,
            tries_of_the_dead: [0; PROCESSES],
            askers: Held::ByNobody,
            // A database that has never been opened is to be made, which is the first recovery.
            whole: false,
            opens: 0,
            deaths: 0,
            restarts: 0,
            seen: Seen::default(),
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        for process in 0..PROCESSES {
            actions.extend(self.next(state, process));
            if state.at[process] == At::Opening && self.asks_now(state, process) {
                // It is given, shared, any lock that nobody holds exclusively, its own among them.
                let given = (0..PROCESSES).filter(|other| !state.exclusively(*other));
                actions.push(Action::Tries(process, None));
                actions.extend(given.map(|other| Action::Tries(process, Some(other))));
            }
            if state.at[process] != At::Away && state.deaths < self.deaths {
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
        // A restart with nothing open, nothing held and nothing recovered is the state it starts from.
        let anything = state.whole
            || state.at.iter().any(|at| *at != At::Away)
            || state.recovery_lock != Held::ByNobody
            || state.own_of_the_dead != 0
            || state.tries_of_the_dead != [0; PROCESSES]
            || state.askers != Held::ByNobody;
        if anything && state.restarts < self.restarts {
            actions.push(Action::Restarts);
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        match *action {
            Action::Begins(process) => {
                state.opens += 1;
                state.at[process] = At::Opening;
            }
            Action::TakesTheRecoveryLock(process) => {
                assert_eq!(state.recovery_lock, Held::ByNobody, "the recovery lock is held by one at a time");
                state.recovery_lock = Held::By(process);
            }
            Action::Tries(process, given) => state.at[process] = At::Asking(given),
            Action::Asks(process) => {
                if state.somebody_but(process) {
                    state.seen.refused_by_the_dead |= state.own & !(1 << process) == 0 && state.own_of_the_dead != 0;
                    state.at[process] = At::Refused;
                } else {
                    if !self.protocol.asking_takes_nothing {
                        state.askers = Held::By(process);
                    }
                    state.at[process] = At::Alone;
                }
            }
            Action::BeginsRecovery(process) => {
                state.whole = false;
                state.at[process] = At::Recovering;
            }
            Action::EndsRecovery(process) => {
                state.whole = true;
                state.seen.recovered_after_a_death_in_recovery |= state.seen.died_recovering;
                state.seen.recovered_after_a_restart |= state.seen.restarted;
                state.seen.died_recovering = false;
                state.seen.restarted = false;
                state.at[process] = At::Recovered;
            }
            Action::LetsTheRecoveryLockGo(process) => {
                assert!(state.holds_the_recovery_lock(process));
                state.recovery_lock = Held::ByNobody;
            }
            Action::TakesItsOwnLock(process) => {
                state.own |= 1 << process;
                state.seen.waited_for_a_try_of_the_dead |= state.seen.waiting & (1 << process) != 0;
                state.seen.waiting &= !(1 << process);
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
                state.deaths += 1;
                state.seen.died_recovering |= state.at[process] == At::Recovering;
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
                state.seen.waiting &= !(1 << process);
                state.at[process] = At::Away;
            }
            Action::TheRecoveryLockOfTheDeadGoes => {
                state.seen.recovery_lock_went_first |= state.own_of_the_dead != 0;
                state.recovery_lock = Held::ByNobody;
            }
            Action::AnOwnLockOfTheDeadGoes(process) => {
                state.seen.own_lock_went_first |= state.recovery_lock == Held::ByTheDead;
                state.own_of_the_dead &= !(1 << process);
            }
            Action::ATryOfTheDeadGoes(process) => state.tries_of_the_dead[process] -= 1,
            Action::TheAskersLockOfTheDeadGoes => state.askers = Held::ByNobody,
            Action::Restarts => {
                state.restarts += 1;
                state.seen.died_recovering |= state.at.contains(&At::Recovering);
                state.seen.restarted = true;
                state.at = [At::Away; PROCESSES];
                state.recovery_lock = Held::ByNobody;
                state.own = 0;
                state.own_of_the_dead = 0;
                state.tries_of_the_dead = [0; PROCESSES];
                state.seen.waiting = 0;
                state.askers = Held::ByNobody;
                state.whole = false;
            }
        }
        for process in 0..PROCESSES {
            let wants = matches!(state.at[process], At::Recovered | At::Refused) && !state.holds_its_own_lock(process);
            if wants && state.tries_of_the_dead[process] > 0 {
                state.seen.waiting |= 1 << process;
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{At, Held, State};

    /// While a process recovers, no other has the database open and no other recovers.
    pub fn recovery_runs_alone(state: &State) -> bool {
        let recovering = state.at.iter().filter(|at| **at == At::Recovering).count();
        recovering == 0 || (recovering == 1 && !state.at.contains(&At::Open))
    }

    /// A process that has the database open has one a recovery finished, on a machine that has not restarted
    /// since.
    pub fn what_is_open_was_recovered(state: &State) -> bool {
        state.whole || !state.at.contains(&At::Open)
    }

    /// Nothing is opening, nothing is open, and the dead hold nothing.
    pub fn at_rest(state: &State) -> bool {
        let the_dead_hold_nothing = state.recovery_lock == Held::ByNobody
            && state.own_of_the_dead == 0
            && state.tries_of_the_dead == [0; super::PROCESSES]
            && state.askers == Held::ByNobody;
        state.at.iter().all(|at| *at == At::Away) && the_dead_hold_nothing
    }

    /// Two processes have the database open at once.
    pub fn two_are_open(state: &State) -> bool {
        state.at.iter().filter(|at| **at == At::Open).count() >= 2
    }

    /// A recovery ended after another process had died in one.
    pub fn a_recovery_follows_a_death_in_recovery(state: &State) -> bool {
        state.seen.recovered_after_a_death_in_recovery
    }

    /// A recovery ended after the machine had restarted.
    pub fn a_recovery_follows_a_restart(state: &State) -> bool {
        state.seen.recovered_after_a_restart
    }

    /// An opener was refused by a lock that only the dead still held: whoever had the database open was gone.
    pub fn an_opener_is_refused_by_the_dead(state: &State) -> bool {
        state.seen.refused_by_the_dead
    }

    /// A dead process's recovery lock was let go while its own lock was still held.
    pub fn the_recovery_lock_of_the_dead_goes_first(state: &State) -> bool {
        state.seen.recovery_lock_went_first
    }

    /// A dead process's own lock was let go while its recovery lock was still held.
    pub fn an_own_lock_of_the_dead_goes_first(state: &State) -> bool {
        state.seen.own_lock_went_first
    }

    /// An asker died holding a lock it had been given shared, and another asked while the dead still held it.
    pub fn an_opener_asks_past_a_try_of_the_dead(state: &State) -> bool {
        state.tries_of_the_dead != [0; super::PROCESSES] && state.at.iter().any(|at| matches!(at, At::Asking(_)))
    }

    /// A process took its own lock after waiting for a dead asker's shared lock on it to go.
    pub fn a_process_waits_for_a_try_of_the_dead(state: &State) -> bool {
        state.seen.waited_for_a_try_of_the_dead
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Opening, Protocol};
    use crate::explore::{Check, Finding};

    fn check(model: &Opening) -> Check<'_, Opening> {
        Check::new(model)
            .may_end(holds::at_rest)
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

    const RUN: Opening = Opening { protocol: Protocol::DESIGN, locks_linger: true, opens: 7, deaths: 3, restarts: 2 };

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
}
