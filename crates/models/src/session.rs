//! Opening: which process recovers, and which joins the ones already there.
//!
//! `docs/design.md` has no boot id. Whether the machine has restarted since the database was last open is asked of
//! a lock: every process that has the database open holds the liveness lock shared, and an opener that can take it
//! exclusively has found nobody. If nobody is there, the shared state cannot be trusted and the opener recovers.
//! If somebody is, the machine has not restarted, and the opener joins.
//!
//! Two locks do this, and what the model is for is the order they are taken and let go in:
//!
//! - **The opener asks while it holds the recovery lock.** One that asked without it could be refused by a process
//!   that is in recovery, take that for a process that is open, and join when the recovering process dies.
//! - **It keeps the recovery lock until it holds the liveness lock shared**, whether it recovered or was refused.
//!   Between letting the one go and taking the other, another opener can find nobody, start recovery, and die in
//!   it. `flock` changes a lock's kind by dropping it first, so one that recovered is in that gap however it goes
//!   from exclusive to shared.
//! - **A process holds the liveness lock for as long as it is open.**
//!
//! A process can die at any step and the machine can restart at any time. A recovery that has begun and not ended
//! leaves the shared state as untrustworthy as a restart does: it is what rewrites it.
//!
//! What it leaves out: recovery because of the poison flag, which runs with processes open and is told to them by
//! the flag, and everything recovery does, which is `journal.rs`.

use crate::explore::Model;

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// An opener asks whether anyone is alive while it holds the recovery lock. Without this it takes the recovery
    /// lock only once it has found nobody, to recover under.
    pub asked_under_the_recovery_lock: bool,
    /// An opener that was refused keeps the recovery lock until it holds the liveness lock shared.
    pub kept_until_shared_by_one_refused: bool,
    /// An opener that recovered keeps the recovery lock until it holds the liveness lock shared.
    pub kept_until_shared_by_one_that_recovered: bool,
    /// A process holds the liveness lock, shared, for as long as it is open.
    pub liveness_held_while_open: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        asked_under_the_recovery_lock: true,
        kept_until_shared_by_one_refused: true,
        kept_until_shared_by_one_that_recovered: true,
        liveness_held_while_open: true,
    };
}

/// [`PROCESSES`] processes that open and close one database, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Opening {
    /// The rules in force.
    pub protocol: Protocol,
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
    /// It asked, and found nobody: it holds the liveness lock exclusively.
    Alone,
    /// It is recovering.
    Recovering,
    /// It has recovered, and still holds the liveness lock exclusively.
    Recovered,
    /// It has let the exclusive lock go and does not yet hold it shared.
    Between,
    /// It asked, and was refused: somebody holds the liveness lock.
    Refused,
    /// It holds the liveness lock shared, and is about to be open.
    Joined,
    /// It has the database open, and reads and writes it.
    Open,
}

/// One thing that can happen. The number is the process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It begins to open the database.
    Begins(usize),
    /// It takes the recovery lock, which it has waited for.
    TakesTheRecoveryLock(usize),
    /// It tries to take the liveness lock exclusively, and has it or is refused.
    Asks(usize),
    /// It begins recovery: from here until recovery ends, the shared state is not to be trusted.
    BeginsRecovery(usize),
    /// It ends recovery.
    EndsRecovery(usize),
    /// It lets the recovery lock go.
    LetsTheRecoveryLockGo(usize),
    /// It lets the liveness lock go, which it held exclusively.
    LetsTheExclusiveLockGo(usize),
    /// It takes the liveness lock shared, which it has waited for while another held it exclusively.
    TakesTheLockShared(usize),
    /// It is open, having let go of the recovery lock if it still held it.
    Opens(usize),
    /// It closes the database.
    Closes(usize),
    /// It dies, and the system lets go of every lock it held.
    Dies(usize),
    /// The machine restarts.
    Restarts,
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    at: [At; PROCESSES],
    /// Which process holds the recovery lock.
    recovery_lock: Option<usize>,
    /// Which process holds the liveness lock exclusively, and which hold it shared, a bit each.
    exclusive: Option<usize>,
    shared: u8,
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
    /// A process that was refused joined when nobody else held the liveness lock: the one that refused it was gone.
    joined_alone: bool,
    /// A process waited for the liveness lock shared while another held it exclusively, and then had it.
    joined_one_that_recovered: bool,
    /// The machine has restarted, and no recovery has ended since.
    restarted: bool,
    /// A recovery ended after a restart.
    recovered_after_a_restart: bool,
}

impl State {
    fn holds_the_recovery_lock(&self, process: usize) -> bool {
        self.recovery_lock == Some(process)
    }

    /// Nobody holds the liveness lock, in either way.
    fn nobody(&self) -> bool {
        self.exclusive.is_none() && self.shared == 0
    }
}

impl Opening {
    /// What a process does next, if it can do it now.
    fn next(&self, state: &State, process: usize) -> Option<Action> {
        let rules = self.protocol;
        let holds = state.holds_the_recovery_lock(process);
        let the_recovery_lock = || state.recovery_lock.is_none().then_some(Action::TakesTheRecoveryLock(process));
        let shared = || state.exclusive.is_none().then_some(Action::TakesTheLockShared(process));
        match state.at[process] {
            At::Away => (state.opens < self.opens).then_some(Action::Begins(process)),
            At::Opening if rules.asked_under_the_recovery_lock && !holds => the_recovery_lock(),
            At::Opening => Some(Action::Asks(process)),
            // Recovery is under the recovery lock, whenever it was taken.
            At::Alone if !holds => the_recovery_lock(),
            At::Alone => Some(Action::BeginsRecovery(process)),
            At::Recovering => Some(Action::EndsRecovery(process)),
            At::Recovered if holds && !rules.kept_until_shared_by_one_that_recovered => {
                Some(Action::LetsTheRecoveryLockGo(process))
            }
            At::Recovered => Some(Action::LetsTheExclusiveLockGo(process)),
            At::Refused if holds && !rules.kept_until_shared_by_one_refused => {
                Some(Action::LetsTheRecoveryLockGo(process))
            }
            At::Between | At::Refused if !rules.liveness_held_while_open => Some(Action::Opens(process)),
            At::Between | At::Refused => shared(),
            At::Joined => Some(Action::Opens(process)),
            At::Open => Some(Action::Closes(process)),
        }
    }

    /// Every lock a process holds is let go: by the process as it closes, or by the system when it dies.
    fn let_go(state: &mut State, process: usize) {
        if state.recovery_lock == Some(process) {
            state.recovery_lock = None;
        }
        if state.exclusive == Some(process) {
            state.exclusive = None;
        }
        state.shared &= !(1 << process);
    }
}

impl Model for Opening {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            at: [At::Away; PROCESSES],
            recovery_lock: None,
            exclusive: None,
            shared: 0,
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
            if state.at[process] != At::Away && state.deaths < self.deaths {
                actions.push(Action::Dies(process));
            }
        }
        // A restart with nothing open and nothing recovered is the state it starts from.
        let anything = state.whole || state.at.iter().any(|at| *at != At::Away);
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
                assert!(state.recovery_lock.is_none(), "the recovery lock is held by one process at a time");
                state.recovery_lock = Some(process);
            }
            Action::Asks(process) => {
                if state.nobody() {
                    state.exclusive = Some(process);
                    state.at[process] = At::Alone;
                } else {
                    state.at[process] = At::Refused;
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
                state.recovery_lock = None;
            }
            Action::LetsTheExclusiveLockGo(process) => {
                assert_eq!(state.exclusive, Some(process));
                state.exclusive = None;
                state.at[process] = At::Between;
            }
            Action::TakesTheLockShared(process) => {
                assert!(state.exclusive.is_none(), "a lock held exclusively is shared with nobody");
                state.seen.joined_alone |= state.at[process] == At::Refused && state.shared == 0;
                state.seen.joined_one_that_recovered |=
                    state.at[process] == At::Refused && state.at.contains(&At::Between);
                state.shared |= 1 << process;
                state.at[process] = At::Joined;
            }
            Action::Opens(process) => {
                if state.holds_the_recovery_lock(process) {
                    state.recovery_lock = None;
                }
                state.at[process] = At::Open;
            }
            Action::Closes(process) => {
                Self::let_go(&mut state, process);
                state.at[process] = At::Away;
            }
            Action::Dies(process) => {
                state.deaths += 1;
                state.seen.died_recovering |= state.at[process] == At::Recovering;
                Self::let_go(&mut state, process);
                state.at[process] = At::Away;
            }
            Action::Restarts => {
                state.restarts += 1;
                state.seen.died_recovering |= state.at.contains(&At::Recovering);
                state.seen.restarted = true;
                state.at = [At::Away; PROCESSES];
                state.recovery_lock = None;
                state.exclusive = None;
                state.shared = 0;
                state.whole = false;
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{At, State};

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

    /// Nothing is opening and nothing is open.
    pub fn at_rest(state: &State) -> bool {
        state.at.iter().all(|at| *at == At::Away)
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

    /// A process that was refused joined with nobody else there: whoever refused it had gone.
    pub fn one_that_was_refused_joins_alone(state: &State) -> bool {
        state.seen.joined_alone
    }

    /// A process that was refused took the lock shared while the one that had recovered was between exclusive and
    /// shared.
    pub fn one_joins_in_the_gap_of_one_that_recovered(state: &State) -> bool {
        state.seen.joined_one_that_recovered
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

    const RUN: Opening = Opening { protocol: Protocol::DESIGN, opens: 7, deaths: 3, restarts: 2 };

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
            .sometimes("one that was refused joins alone", holds::one_that_was_refused_joins_alone)
            .run();
        report.assert_holds();
        eprintln!("session: opening: {} states, depth {}", report.states, report.depth);
    }

    /// The opener is refused by a process that is recovering, which then dies there. The opener takes the lock
    /// shared, as if the one that refused it had been open.
    #[test]
    fn an_opener_that_asks_without_the_recovery_lock_joins_a_recovery_nobody_finished() {
        let model = without(|rules| rules.asked_under_the_recovery_lock = false);
        assert_eq!(broken(&model), "what is open was recovered");
    }

    /// The one that refused it goes, another opener finds nobody, begins recovery and dies in it, and the first
    /// then takes the lock shared.
    #[test]
    fn one_refused_that_lets_the_recovery_lock_go_early_joins_a_recovery_nobody_finished() {
        let model = without(|rules| rules.kept_until_shared_by_one_refused = false);
        assert_eq!(broken(&model), "what is open was recovered");
    }

    /// It recovered, and in the gap before it holds the lock shared another opener finds nobody, begins recovery
    /// and dies in it.
    #[test]
    fn one_that_recovered_and_lets_the_recovery_lock_go_early_opens_a_recovery_nobody_finished() {
        let model = without(|rules| rules.kept_until_shared_by_one_that_recovered = false);
        assert_eq!(broken(&model), "what is open was recovered");
    }

    /// With the recovery lock kept until the lock is shared, the gap `flock` leaves between exclusive and shared is
    /// one nobody can ask in: an opener that joins then was refused before it.
    #[test]
    fn nobody_asks_between_exclusive_and_shared() {
        let report = check(&RUN)
            .always("nobody is refused in the gap", |state| !holds::one_joins_in_the_gap_of_one_that_recovered(state))
            .run();
        report.assert_holds();
    }

    #[test]
    fn a_process_open_without_the_liveness_lock_has_recovery_run_under_it() {
        let model = without(|rules| rules.liveness_held_while_open = false);
        assert_eq!(broken(&model), "recovery runs alone");
    }
}
