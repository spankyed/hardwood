//! Durability with a write held open: a sync while a unit holds the writer, then the unit's commit or its abort.
//!
//! A unit holds the writer lock across its caller's calls (`unit.rs`), an await among them. A sync that took the lock
//! to note what to make durable would wait for the unit, every other thread's and process's among them, and the
//! unit's own thread would wait on itself. What a sync notes is the newest commit and where its record ends, which an
//! open write does not move: its records lie past where it began, and are no commit's until it commits. So a sync
//! notes without waiting for the writer (`docs/design.md`, Durability):
//!
//! - **The writer's own thread notes under the lock it holds**: the commit before its write, not what its write has
//!   appended. What it cannot vouch for it appends again in place, all of it before where its write began, so that
//!   giving the write up, which zeroes from there, takes none of it.
//! - **Any other notes without the lock**, where it vouches for every record it would publish (`publish.rs` has how
//!   it reads the number and the tail without the lock). Where it would have to append again, it takes the lock, as
//!   a sync did before, and waits for the unit: appending again is the writer's.
//!
//! The model is `vouch.rs`'s journal, a record a commit, with a writer lock and a write held open in it. A process
//! takes the lock, appends records that are pending until it commits them or gives them up, and may sync at any
//! step; another process syncs whenever it likes. A process that dies holding the lock leaves its pending records to
//! the next writer, which gives them up. It is asked that nothing acknowledged durable is lost or is not committed,
//! and that a sync by a process that vouches for what it would publish is not held off by a write held open.
//!
//! What it leaves out: how a sync reads the number without the lock (`publish.rs`), segments, and recovery after a
//! failed sync (`poison.rs`, `failed_sync.rs`).

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A sync on the writer's own thread notes the commit before its write. Without it, it notes what the write has
    /// appended, as if it were committed.
    pub the_writer_notes_the_commit_before_its_write: bool,
    /// A sync that vouches for what it would publish notes without the writer lock. Without it, every sync takes the
    /// lock to note, and waits for a write held open.
    pub a_sync_notes_without_the_lock: bool,
}

impl Protocol {
    /// Both.
    pub const DESIGN: Protocol =
        Protocol { the_writer_notes_the_commit_before_its_write: true, a_sync_notes_without_the_lock: true };
}

/// How many processes there are.
const PROCESSES: usize = 3;

/// A journal, its processes, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Holding {
    /// The rules in force.
    pub protocol: Protocol,
    /// Records appended in the run, pending or committed.
    pub records: u8,
    /// Write-backs that fail.
    pub failures: u8,
    /// Processes that die.
    pub deaths: u8,
    /// How many processes write, the first ones: the rest only sync.
    pub writers: usize,
    /// Whether the writer syncs while it holds the lock. Not where it is busy with its caller's calls, an await among
    /// them, which is when what others do is asked.
    pub writer_syncs: bool,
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
    /// The committed number its sync noted, if it is syncing.
    syncing: Option<u8>,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// Every record in the journal: those under `committed` are commits, the rest a write's, pending.
    records: Vec<Record>,
    committed: u8,
    /// Which process holds the writer lock.
    holder: Option<usize>,
    processes: [Process; PROCESSES],
    durable: u8,
    poisoned: bool,
    /// The time: one more at each open and each write.
    clock: u8,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// A write held open gave up records after another process's sync had begun while it was open.
    gave_up_beside_a_sync: bool,
    /// The writer's own thread appended again while its write was open.
    appended_again_under_its_write: bool,
    /// A process other than the writer published a durable number while a write was held open.
    published_beside_a_write: bool,
}

/// How much of what [`Holding`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    appended: u8,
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
    /// It takes the writer lock, giving up what a dead holder left pending.
    Take(usize),
    /// It appends a record of its write, pending.
    Append(usize),
    /// It commits what it appended, if anything, and lets the lock go.
    Commit(usize),
    /// It gives up what it appended, from where its write began, and lets the lock go.
    Abort(usize),
    /// A record is written back.
    WriteBack(usize),
    /// A record's write-back fails.
    Fail(usize),
    /// A process notes the committed number and begins to sync.
    Note(usize),
    /// Its sync returns.
    Synced(usize),
    /// It appends again, in place, the committed stretch it cannot vouch for.
    AppendAgain(usize),
    /// It dies.
    Die(usize),
}

impl Holding {
    /// The newest number a process's sync may publish: what it noted, as far as it vouches for every record from
    /// the durable number on.
    fn vouched(system: &System, process: usize, noted: u8) -> u8 {
        let Some(opened) = system.processes[process].opened else { return system.durable };
        let mut upto = system.durable;
        while upto < noted && system.records.get(usize::from(upto)).is_some_and(|record| record.written >= opened) {
            upto += 1;
        }
        upto
    }

    /// Whether a process cannot vouch for a committed record from the durable number on.
    fn stuck(system: &System, process: usize) -> bool {
        Self::vouched(system, process, system.committed) < system.committed
    }

    /// What a process's sync notes, holding the lock or not.
    fn noted(&self, system: &System, process: usize) -> u8 {
        let holds = system.holder == Some(process);
        if holds && !self.protocol.the_writer_notes_the_commit_before_its_write {
            system.records.len() as u8
        } else {
            system.committed
        }
    }
}

impl Parted for Holding {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let process = Process { alive: true, opened: None, told: false, syncing: None };
        let system = System {
            records: Vec::new(),
            committed: 0,
            holder: None,
            processes: [process; PROCESSES],
            durable: 0,
            poisoned: false,
            clock: 0,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate().filter(|(_, process)| process.alive) {
            if spent.deaths < self.deaths {
                actions.push(Action::Die(at));
            }
            if process.opened.is_none() {
                actions.push(Action::Open(at));
                continue;
            }
            if system.poisoned {
                continue;
            }
            let holds = system.holder == Some(at);
            match system.holder {
                None if at < self.writers => actions.push(Action::Take(at)),
                None => {}
                Some(_) if holds => {
                    if spent.appended < self.records {
                        actions.push(Action::Append(at));
                    }
                    actions.push(Action::Commit(at));
                    if system.records.len() > usize::from(system.committed) {
                        actions.push(Action::Abort(at));
                    }
                }
                Some(_) => {}
            }
            // A sync: what it cannot vouch for it appends again first, which is the writer's to do, so under the
            // lock; what it can, it notes, under the lock or, by the rule, without it.
            if holds && !self.writer_syncs {
                continue;
            }
            match process.syncing {
                Some(_) => actions.push(Action::Synced(at)),
                None if Self::stuck(system, at) => {
                    if holds {
                        actions.push(Action::AppendAgain(at));
                    }
                }
                None if holds || system.holder.is_none() || self.protocol.a_sync_notes_without_the_lock => {
                    actions.push(Action::Note(at));
                }
                None => {}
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
            Action::Take(at) => {
                // What a dead holder appended and never committed is given up by the next.
                system.records.truncate(usize::from(system.committed));
                system.holder = Some(at);
            }
            Action::Append(_) => {
                system.clock += 1;
                system.records.push(Record { is: Is::Cached, written: system.clock });
            }
            Action::Commit(_) => {
                system.committed = system.records.len() as u8;
                system.holder = None;
            }
            Action::Abort(_) => {
                // Given up from where the write began: the committed number's record's end.
                system.records.truncate(usize::from(system.committed));
                system.holder = None;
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
            Action::Note(at) => system.processes[at].syncing = Some(self.noted(&system, at)),
            Action::Synced(at) => {
                let noted = system.processes[at].syncing.take().expect("it noted");
                if system.processes[at].told {
                    system.processes[at].told = false;
                    system.poisoned = true;
                } else {
                    // A sync writes back what is in the cache, the open write's records among them. What the system
                    // marked clean it does not write.
                    for record in &mut system.records {
                        if record.is == Is::Cached {
                            record.is = Is::Written;
                        }
                    }
                    system.durable = system.durable.max(Self::vouched(&system, at, noted));
                }
            }
            Action::AppendAgain(_) => {
                // Every committed record from the durable number on is written again, where it is, now: none of the
                // open write's, which lie past where it began.
                system.clock += 1;
                let now = system.clock;
                let (from, to) = (usize::from(system.durable), usize::from(system.committed));
                for record in &mut system.records[from..to] {
                    *record = Record { is: Is::Cached, written: now };
                }
            }
            Action::Die(at) => {
                system.processes[at] = Process { alive: false, opened: None, told: false, syncing: None };
                if system.holder == Some(at) {
                    system.holder = None;
                }
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        let open = |system: &System| system.records.len() > usize::from(system.committed);
        match *action {
            Action::Abort(at) => {
                ghost.gave_up_beside_a_sync |= open(before)
                    && before
                        .processes
                        .iter()
                        .enumerate()
                        .any(|(other, process)| other != at && process.syncing.is_some());
            }
            Action::AppendAgain(at) => {
                ghost.appended_again_under_its_write |= before.holder == Some(at) && open(before)
            }
            Action::Synced(at) => {
                ghost.published_beside_a_write |=
                    after.durable > before.durable && before.holder.is_some_and(|holder| holder != at) && open(before);
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Append(_) => spent.appended += 1,
            Action::Fail(_) => spent.failures += 1,
            Action::Die(_) => spent.deaths += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Holding, Is, State};

    /// What is acknowledged durable is committed, and none of it is lost: nothing a write held open appended, which
    /// it may yet give up, and nothing whose write-back failed.
    pub fn nothing_durable_is_lost_or_uncommitted(state: &State) -> bool {
        let system = &state.system;
        system.durable <= system.committed
            && system.records.iter().take(usize::from(system.durable)).all(|record| record.is != Is::Lost)
    }

    /// Every committed record is durable, or the session is poisoned.
    pub fn every_commit_is_durable_or_poisoned(state: &State) -> bool {
        state.system.durable == state.system.committed || state.system.poisoned
    }

    /// A process that is not the writer, with a write held open, vouches for every committed record from the
    /// durable number on: its sync is to make them durable.
    pub fn one_beside_a_write_vouches_for_what_is_committed(state: &State) -> bool {
        let system = &state.system;
        system.holder.is_some()
            && system.durable < system.committed
            && !system.poisoned
            && (0..system.processes.len()).any(|at| {
                let process = &system.processes[at];
                system.holder != Some(at) && process.alive && process.opened.is_some() && !Holding::stuck(system, at)
            })
    }

    /// A write held open gave up its records while another process's sync was under way.
    pub fn a_write_gives_up_beside_a_sync(state: &State) -> bool {
        state.ghost.gave_up_beside_a_sync
    }

    /// The writer appended again while its write was open.
    pub fn the_writer_appends_again_under_its_write(state: &State) -> bool {
        state.ghost.appended_again_under_its_write
    }

    /// Another process published a durable number while a write was held open.
    pub fn a_sync_publishes_beside_a_write(state: &State) -> bool {
        state.ghost.published_beside_a_write
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Holding, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: Holding = Holding {
        protocol: Protocol::DESIGN,
        records: 2,
        failures: 1,
        deaths: 1,
        writers: super::PROCESSES,
        writer_syncs: true,
    };

    /// One writer, busy with its caller's calls, and nothing failing or dying: what is asked is whether the others
    /// wait for it.
    const BUSY: Holding = Holding { records: 3, failures: 0, deaths: 0, writers: 1, writer_syncs: false, ..RUN };

    fn safety(model: &Holding) -> Check<'_, Holding> {
        Check::new(model)
            .may_end(|_| true)
            .limit(8_000_000)
            .always("nothing durable is lost or uncommitted", holds::nothing_durable_is_lost_or_uncommitted)
    }

    /// A process beside a write held open, that vouches for what is committed, makes it durable whatever the write
    /// does: fair to every process's sync and to the system's write-back, and to no writer, which may hold the lock
    /// for ever.
    fn not_held_off(model: &Holding) -> Check<'_, Holding> {
        let mut check = Check::new(model).limit(8_000_000);
        for process in 0..super::PROCESSES {
            check = check.fair(move |action| match action {
                Action::Open(at) | Action::Note(at) | Action::Synced(at) => *at == process,
                _ => false,
            });
        }
        check.fair(|action| matches!(action, Action::WriteBack(_))).leads_to(
            "one beside a write that vouches makes what is committed durable",
            holds::one_beside_a_write_vouches_for_what_is_committed,
            holds::every_commit_is_durable_or_poisoned,
        )
    }

    // holds: commit.durable-after-sync
    #[test]
    fn nothing_acknowledged_durable_is_lost_or_uncommitted_with_a_write_held_open() {
        let report = safety(&RUN)
            .sometimes("a write gives up beside a sync", holds::a_write_gives_up_beside_a_sync)
            .sometimes("the writer appends again under its write", holds::the_writer_appends_again_under_its_write)
            .sometimes("a sync publishes beside a write", holds::a_sync_publishes_beside_a_write)
            .run();
        report.assert_holds();
        eprintln!("held: safety: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_sync_that_vouches_is_not_held_off_by_a_write_held_open() {
        let report = not_held_off(&BUSY).run();
        report.assert_holds();
        eprintln!("held: not held off: {} states, depth {}", report.states, report.depth);
    }

    /// The writer's own sync that notes what its write has appended publishes records the write then gives up.
    #[test]
    fn a_writer_that_notes_its_own_write_publishes_what_it_gives_up() {
        let protocol = Protocol { the_writer_notes_the_commit_before_its_write: false, ..Protocol::DESIGN };
        let report = safety(&Holding { protocol, ..RUN }).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        assert_eq!(*property, "nothing durable is lost or uncommitted");
        eprintln!("held: broken by the writer noting its write, in {} steps", trace.steps.len());
    }

    /// Every sync taking the lock to note waits for a write held open, for as long as it is held.
    #[test]
    fn a_sync_that_takes_the_lock_to_note_is_held_off_by_a_write_held_open() {
        let protocol = Protocol { a_sync_notes_without_the_lock: false, ..Protocol::DESIGN };
        let report = not_held_off(&Holding { protocol, ..BUSY }).run();
        let Finding::Never { trace, .. } = &report.finding else { panic!("{report}") };
        eprintln!("held: held off by taking the lock, after {} steps", trace.steps.len());
    }
}
