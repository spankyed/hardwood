//! Whose sync says a commit is durable: a failed write-back is told only to the descriptors that were open when
//! the record was written, so a process vouches for a record only through a descriptor it opened before it.
//!
//! The system's contract (`kernel::system`, held on the simulated machine) is that a sync that fails is told to
//! each descriptor open when what it could not write was written, once, and to none opened after. A process
//! that opens the journal after another appended a record, and syncs, is told nothing of that record's
//! write-back having failed: its sync returns success, and the record is not on the medium. `docs/design.md`
//! (Durability) therefore says a commit is acknowledged by a sync of its own process, or of one that had the
//! journal open before its record was appended.
//!
//! That leaves a stretch no living process can vouch for: one appended by a process that never synced it and is
//! gone, every other process having opened the journal since. Its records may be on the medium or not, and
//! nothing that lives can be told which. So the durable number stops below it, and with it every checkpoint and
//! the journal's trimming. The rule this model holds to is the one recovery after a failed sync already has: the
//! stretch is appended again, by a process that then vouches for it, its own write being one its sync is told of.
//!
//! The model: one journal file of a few records, each appended by a process through its own descriptor, and in
//! the system's cache, on the medium, or lost: its write-back failed, which is told to the descriptors open when
//! it was written. Processes open their descriptor at any time, append, sync and die. A sync notes the committed
//! number before it begins, and a sync told of a failure poisons the session, as design.md says. What a process
//! appends again is written again, now, and is in the cache again.
//!
//! The two rules overlap. A process that cannot vouch for where the durable number stops appends again before it
//! syncs, so by the time its sync returns it vouches for everything from there, and what it may publish is what it
//! noted. Knowing what it vouches for is how it knows that it cannot. A sync that publishes what it noted, with
//! nothing appended again, acknowledges a record whose failed write-back was told to nobody living (six steps).
//!
//! What it leaves out: segments (one file stands for them, and a descriptor of a segment opened late is this),
//! commits' contents, readers, and the recovery a poisoned session needs (`poison.rs`, `failed_sync.rs`).

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is both.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A sync publishes as durable only what its process vouches for: commits whose records were written after
    /// it opened the journal.
    pub a_sync_publishes_what_it_vouches_for: bool,
    /// A process that cannot vouch for the stretch below what it could publish appends it again.
    pub an_unvouched_stretch_is_appended_again: bool,
}

impl Protocol {
    /// Both.
    pub const DESIGN: Protocol =
        Protocol { a_sync_publishes_what_it_vouches_for: true, an_unvouched_stretch_is_appended_again: true };
}

/// How many processes there are.
const PROCESSES: usize = 3;

/// A journal, its processes, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Vouching {
    /// The rules in force.
    pub protocol: Protocol,
    /// Records appended in the run, at most four.
    pub records: u8,
    /// Write-backs that fail.
    pub failures: u8,
    /// Processes that die.
    pub deaths: u8,
}

/// Where a record is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Is {
    /// In the system's cache, not yet written back.
    Cached,
    /// On the medium.
    Written,
    /// Its write-back failed: the system marked it clean, and it is not on the medium.
    Lost,
}

/// A record: where it is, and when it was last written.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Record {
    is: Is,
    written: u8,
}

/// One process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Process {
    alive: bool,
    /// When it opened the journal, if it has.
    opened: Option<u8>,
    /// A failed write-back it is to be told of at its next sync.
    told: bool,
    /// The committed number its sync noted before it began, if it is syncing.
    syncing: Option<u8>,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    records: Vec<Record>,
    processes: [Process; PROCESSES],
    durable: u8,
    poisoned: bool,
    /// The time: one more at each open and each write.
    clock: u8,
}

/// What the checks keep: nothing a step may not see.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost;

/// How much of what [`Vouching`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    failures: u8,
    deaths: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is which process, or which record.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A process opens the journal.
    Open(usize),
    /// It appends a record, which is committed.
    Append(usize),
    /// A record is written back.
    WriteBack(usize),
    /// A record's write-back fails.
    Fail(usize),
    /// A process notes the committed number and begins to sync.
    Note(usize),
    /// Its sync returns.
    Synced(usize),
    /// It appends again the stretch it cannot vouch for.
    AppendAgain(usize),
    /// It dies.
    Die(usize),
}

impl Vouching {
    /// The newest number a process's sync may publish: what it noted, as far as it vouches for every record from
    /// the durable number on.
    fn vouched(&self, system: &System, process: usize, noted: u8) -> u8 {
        let Some(opened) = system.processes[process].opened else { return system.durable };
        if !self.protocol.a_sync_publishes_what_it_vouches_for {
            return noted;
        }
        let mut upto = system.durable;
        while upto < noted && system.records[usize::from(upto)].written >= opened {
            upto += 1;
        }
        upto
    }

    /// Whether a process cannot vouch for the record the durable number stops at, though it is committed.
    fn stuck(system: &System, process: usize) -> bool {
        let Some(opened) = system.processes[process].opened else { return false };
        system.records.get(usize::from(system.durable)).is_some_and(|record| record.written < opened)
    }
}

impl Parted for Vouching {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let process = Process { alive: true, opened: None, told: false, syncing: None };
        let system =
            System { records: Vec::new(), processes: [process; PROCESSES], durable: 0, poisoned: false, clock: 0 };
        vec![Whole { system, ghost: Ghost, spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate().filter(|(_, process)| process.alive) {
            match process.opened {
                None => actions.push(Action::Open(at)),
                Some(_) if system.poisoned => {}
                Some(_) => {
                    if system.records.len() < usize::from(self.records) {
                        actions.push(Action::Append(at));
                    }
                    // A process that cannot vouch for where the durable number stops appends the stretch again
                    // before it syncs again: that is the rule, and not a move it may put off.
                    match process.syncing {
                        None if self.protocol.an_unvouched_stretch_is_appended_again && Self::stuck(system, at) => {
                            actions.push(Action::AppendAgain(at));
                        }
                        None => actions.push(Action::Note(at)),
                        Some(_) => actions.push(Action::Synced(at)),
                    }
                }
            }
            if spent.deaths < self.deaths {
                actions.push(Action::Die(at));
            }
        }
        for (at, record) in system.records.iter().enumerate() {
            if record.is == Is::Cached {
                actions.push(Action::WriteBack(at));
                if spent.failures < self.failures {
                    actions.push(Action::Fail(at));
                }
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Open(at) => {
                system.clock += 1;
                system.processes[at].opened = Some(system.clock);
            }
            Action::Append(_) => {
                system.clock += 1;
                system.records.push(Record { is: Is::Cached, written: system.clock });
            }
            Action::WriteBack(at) => system.records[at].is = Is::Written,
            Action::Fail(at) => {
                system.records[at].is = Is::Lost;
                let written = system.records[at].written;
                for process in system.processes.iter_mut() {
                    // Told to each descriptor open when it was written, and to none opened after.
                    if process.opened.is_some_and(|opened| opened <= written) {
                        process.told = true;
                    }
                }
            }
            Action::Note(at) => system.processes[at].syncing = Some(system.records.len() as u8),
            Action::Synced(at) => {
                let noted = system.processes[at].syncing.take().expect("it noted");
                if system.processes[at].told {
                    system.processes[at].told = false;
                    system.poisoned = true;
                } else {
                    // A sync writes back what is in the cache. What the system marked clean it does not write.
                    for record in system.records.iter_mut().take(usize::from(noted)) {
                        if record.is == Is::Cached {
                            record.is = Is::Written;
                        }
                    }
                    let upto = self.vouched(&system, at, noted);
                    system.durable = system.durable.max(upto);
                }
            }
            Action::AppendAgain(at) => {
                // Every record from the durable number on is written again, now, through its descriptor.
                system.clock += 1;
                let now = system.clock;
                let _ = at;
                for record in system.records.iter_mut().skip(usize::from(system.durable)) {
                    *record = Record { is: Is::Cached, written: now };
                }
            }
            Action::Die(at) => {
                system.processes[at] = Process { alive: false, opened: None, told: false, syncing: None };
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, _: &System, _: &Action, _: &System) -> Ghost {
        *ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Fail(_) => spent.failures += 1,
            Action::Die(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Is, State};

    /// No record under the durable number is lost: nothing acknowledged durable is not on the medium.
    pub fn nothing_durable_is_lost(state: &State) -> bool {
        let system = &state.system;
        system.records.iter().take(usize::from(system.durable)).all(|record| record.is != Is::Lost)
    }

    /// Every record is durable, or the session is poisoned, or no process lives to sync.
    pub fn every_record_is_durable_or_none_can_be(state: &State) -> bool {
        let system = &state.system;
        usize::from(system.durable) == system.records.len()
            || system.poisoned
            || !system.processes.iter().any(|process| process.alive && process.opened.is_some())
    }

    /// The durable number stops below a record that no living process vouches for.
    pub fn a_stretch_no_living_process_vouches_for(state: &State) -> bool {
        let system = &state.system;
        let living: Vec<_> = (0..system.processes.len())
            .filter(|at| system.processes[*at].alive && system.processes[*at].opened.is_some())
            .collect();
        !living.is_empty() && living.iter().all(|at| super::Vouching::stuck(system, *at))
    }

    /// A sync published what was not durable yet, that a process opened later could not have vouched for: a sync
    /// whose process opened the journal after a record was written, and succeeded.
    pub fn a_record_is_lost(state: &State) -> bool {
        state.system.records.iter().any(|record| record.is == Is::Lost)
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Protocol, Vouching, holds};
    use crate::explore::{Check, Finding};

    const RUN: Vouching = Vouching { protocol: Protocol::DESIGN, records: 3, failures: 1, deaths: 1 };

    fn safety(model: &Vouching) -> Check<'_, Vouching> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("nothing durable is lost", holds::nothing_durable_is_lost)
    }

    /// Every run fair to each process and to the system's write-back reaches every record durable, or a poisoned
    /// session, or nobody left to sync.
    fn liveness(model: &Vouching) -> Check<'_, Vouching> {
        let mut check = Check::new(model).limit(8_000_000);
        for process in 0..super::PROCESSES {
            check = check.fair(move |action| match action {
                Action::Open(at) | Action::Note(at) | Action::Synced(at) | Action::AppendAgain(at) => *at == process,
                _ => false,
            });
        }
        check
            .fair(|action| matches!(action, Action::WriteBack(_)))
            // Asked of every state in which it is not so, and not only of the start, where it is.
            .leads_to(
                "every record is durable, or none can be",
                |state| !holds::every_record_is_durable_or_none_can_be(state),
                holds::every_record_is_durable_or_none_can_be,
            )
    }

    #[test]
    fn nothing_acknowledged_durable_is_lost_whoever_syncs() {
        let report = safety(&RUN)
            .sometimes("a record is lost", holds::a_record_is_lost)
            .sometimes("a stretch no living process vouches for", holds::a_stretch_no_living_process_vouches_for)
            .run();
        report.assert_holds();
        eprintln!("vouch: safety: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_stretch_no_living_process_vouches_for_is_appended_again_and_made_durable() {
        let model = Vouching { failures: 0, ..RUN };
        let report = liveness(&model).run();
        report.assert_holds();
        eprintln!("vouch: liveness: {} states, depth {}", report.states, report.depth);
    }

    /// A sync that publishes what it noted, by a process that opened the journal after a record was written and
    /// has not appended it again, acknowledges that record, whose write-back failed and was told to nobody living.
    /// With the stretch appended again the limit does not bind, since a process that cannot vouch appends again
    /// before it syncs; it is how a process knows it cannot. So the two are asked of together here: the publish
    /// the rule refuses, and no appending again to stand in for it.
    #[test]
    fn a_sync_that_publishes_what_it_noted_acknowledges_a_lost_record() {
        let protocol =
            Protocol { a_sync_publishes_what_it_vouches_for: false, an_unvouched_stretch_is_appended_again: false };
        let report = safety(&Vouching { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*property, "nothing durable is lost");
        eprintln!("vouch: broken without vouching, in {} steps", trace.steps.len());
    }

    #[test]
    fn without_appending_again_a_stretch_whose_writer_died_is_never_durable() {
        let protocol = Protocol { an_unvouched_stretch_is_appended_again: false, ..Protocol::DESIGN };
        let report = liveness(&Vouching { protocol, failures: 0, ..RUN }).run();
        let Finding::Never { round, trace, .. } = &report.finding else { panic!("{report}") };
        eprintln!(
            "vouch: never durable without appending again, after {} steps, round {}",
            trace.steps.len(),
            round.len()
        );
    }
}
