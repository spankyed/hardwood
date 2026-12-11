//! A writer that goes idle vouches for what it synced (`docs/track.md`, D2c): a record that carries the durable
//! number, appended once every commit is durable and no record yet says so.
//!
//! A read through an open that writes nothing takes as synced what lies to the end of the newest commit a record
//! names durable, and reads again, at every read, everything after it (D2b). Every record carries the durable number
//! as it was when it was appended, so a writer that goes on committing vouches for its commits by its next record.
//! One that syncs and then has nothing more to write leaves its durable number in the lock file, which such an open
//! cannot see, and the open reads the whole tail again at every read for as long as the writer lives. So once a sync
//! leaves every commit durable, and the last record does not carry that number, a record that carries it is appended.
//! The rules that keep that right, and few:
//!
//! - **Once every commit is durable.** A vouching record carries every commit before it, or it is not appended: one
//!   appended while a commit is not yet durable carries less than the commits before it, and a reader still reads
//!   them again.
//! - **Only where no record vouches.** Under the writer lock it looks at what the last record carries, and appends
//!   nothing if that is the durable number: many processes whose syncs end together append one record, not one each.
//! - **Taken for the commits before it, not for itself.** The record is appended after the sync it vouches for, and
//!   is not synced by it: a reader takes as synced what lies to the end of the newest commit it names, and reads
//!   the record itself again, as it does any record after that.
//! - **Looked at again once the lock is let go.** The writer lock is tried, never waited for, so a sync that finds
//!   it held leaves the record to whoever holds it: and that one looks again once it has let go, since what it looked
//!   at under the lock may have been before the sync. Without it a write held open while a sync ends, and let go of
//!   with nothing committed, leaves every commit durable and none vouched. It looks again after every hold, with no
//!   count: one process may be left the record by one sync after another, each finding it holding the lock it took
//!   to vouch for the one before, and a process that stops after so many looks leaves the next unvouched. What ends
//!   it is the durable number's range. While a process holds the lock nothing commits, so the durable number rises
//!   in a hold only toward a committed number set before it; a look that finds no record wanted ends the round, and
//!   a record appended carries the durable number, so the next round wants a rise past it. A process goes round at
//!   most once for each commit made durable while it held the lock.
//!
//! **The model.** Processes each write, committing or letting go of the write with nothing committed, and sync what
//! they committed, as `wait_durable` does. A commit appends a record that carries the durable number as it then is.
//! A sync notes the commits and records there are, writes back those records, and raises the durable number to what
//! it noted. A process whose sync left every commit durable, or that let go of the writer lock, looks at the lock
//! file's words without the lock: if every commit is durable and the last record carries less, it tries the writer
//! lock, and if it takes it looks again under it, appends the record if it is still wanted, and lets go. Looking,
//! trying the lock, appending and letting go are each a step, as they are in the kernel, where another process may
//! move between any two. A reader is a function of the records alone: what it takes as synced.
//!
//! **What it leaves out.** A crash, and what recovery makes of the records (`journal.rs`: it publishes the durable
//! number the last record read carries, which a vouching record carries truly, since it is appended after the sync
//! of every commit it names); the sync lock and who syncs whose commits (`group_sync.rs`); a sync that fails
//! (`failed_sync.rs`, `poison.rs`); epochs, since a record is appended in the epoch begun, as a commit's is
//! (`epochs.rs`); and segments.

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A sync that leaves every commit durable looks to vouch for it.
    pub vouched_once_idle: bool,
    /// A vouching record is appended only once every commit is durable.
    pub once_every_commit_is_durable: bool,
    /// It is appended only where the last record does not carry the durable number already.
    pub only_where_none_vouches: bool,
    /// A reader takes it as vouching for the commits before it, and not for itself.
    pub taken_for_the_commits_before_it: bool,
    /// A process that lets go of the writer lock looks again.
    pub looked_at_again_once_let_go: bool,
}

impl Protocol {
    /// The protocol as D2c has it (`docs/track.md`); `docs/design.md` takes it with the code (Read-only media).
    pub const DESIGN: Protocol = Protocol {
        vouched_once_idle: true,
        once_every_commit_is_durable: true,
        only_where_none_vouches: true,
        taken_for_the_commits_before_it: true,
        looked_at_again_once_let_go: true,
    };
}

/// How many processes there are.
const PROCESSES: usize = 3;

/// Processes writing and syncing one journal, and how much they may do.
#[derive(Clone, Copy, Debug)]
pub struct Idle {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits in the run.
    pub commits: u8,
    /// Writes let go of with nothing committed.
    pub aborts: u8,
    /// How many times at most a process that took the writer lock to vouch looks again once it has let go of it: `None`,
    /// as the design has it, for every time, ended by the durable number's range and not by a count.
    pub looks: Option<u8>,
}

/// What a record is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    Commit,
    Vouch,
}

/// A record: what it is, the durable number it carries, and whether it is written back.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Record {
    kind: Kind,
    carries: u8,
    written: bool,
}

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Phase {
    /// Nothing under way.
    Idle,
    /// It holds the writer lock for a write.
    Writing,
    /// It is syncing what it noted: commits and records.
    Syncing { commits: u8, records: u8 },
    /// It is to look at the lock file's words, and, where looks are counted, may look this many times more after a
    /// hold to vouch.
    Looking { left: u8 },
    /// It looked and a record is wanted: it is to try the writer lock.
    Trying { left: u8 },
    /// It holds the writer lock to vouch.
    Vouching { left: u8 },
    /// It looked under the lock and is to let go of it.
    Letting { left: u8 },
}

/// One process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Process {
    phase: Phase,
    /// It committed and has not synced since.
    wants: bool,
}

/// What the system holds.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    records: Vec<Record>,
    processes: [Process; PROCESSES],
    /// The newest commit, by number: the lock file's word.
    committed: u8,
    /// The durable number: the lock file's word.
    durable: u8,
    /// The process that holds the writer lock.
    holder: Option<usize>,
}

impl System {
    /// What the last record carries: the lock file's word, since each record is published with it.
    fn last_carries(&self) -> u8 {
        self.records.last().map_or(0, |record| record.carries)
    }
}

/// What the checks keep: nothing a step may not see.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost;

/// How much of what [`Idle`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    aborts: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that can happen. The number is which process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// It takes the writer lock for a write.
    Begin(usize),
    /// It commits, and lets go of the lock.
    Commit(usize),
    /// It lets go of the write with nothing committed.
    Abort(usize),
    /// It notes what to sync.
    Note(usize),
    /// Its sync returns.
    Synced(usize),
    /// It looks at the lock file's words.
    Look(usize),
    /// It tries the writer lock.
    Try(usize),
    /// Under the lock, it looks again, and appends a vouching record if one is still wanted.
    Vouch(usize),
    /// It lets go of the lock it took to vouch.
    LetGo(usize),
}

impl Idle {
    /// Whether a vouching record is wanted, as the lock file's words say: every commit durable, if that rule is
    /// kept, and the last record carrying less than the durable number, if that one is.
    fn wanted(&self, system: &System) -> bool {
        (!self.protocol.once_every_commit_is_durable || system.durable == system.committed)
            && (!self.protocol.only_where_none_vouches || system.last_carries() < system.durable)
            && system.durable > 0
    }

    /// How many more times a process may look again, as it begins to look: none counted, where looks are not.
    fn looks(&self) -> u8 {
        self.looks.unwrap_or(0)
    }

    /// Where a process goes once it lets go of the writer lock: to look again, if that rule is kept and, where looks
    /// are counted, it has one left.
    fn let_go(&self, left: Option<u8>) -> Phase {
        if !self.protocol.looked_at_again_once_let_go {
            return Phase::Idle;
        }
        match (self.looks, left) {
            (None, _) => Phase::Looking { left: 0 },
            (Some(_), Some(left)) => Phase::Looking { left },
            (Some(_), None) => Phase::Idle,
        }
    }

    /// Where a reader takes the synced bytes to end: past the record of the newest commit a record names durable;
    /// or, without that rule, past the last record that names it.
    fn read_to(&self, system: &System) -> usize {
        let named = system.records.iter().map(|record| record.carries).max().unwrap_or(0);
        if named == 0 {
            return 0;
        }
        if self.protocol.taken_for_the_commits_before_it {
            let mut commits = 0;
            for (at, record) in system.records.iter().enumerate() {
                commits += u8::from(record.kind == Kind::Commit);
                if commits == named {
                    return at + 1;
                }
            }
            unreachable!("a record names a commit there is");
        }
        system.records.iter().rposition(|record| record.carries == named).map_or(0, |at| at + 1)
    }
}

impl Parted for Idle {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let process = Process { phase: Phase::Idle, wants: false };
        let system =
            System { records: Vec::new(), processes: [process; PROCESSES], committed: 0, durable: 0, holder: None };
        vec![Whole { system, ghost: Ghost, spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, process) in system.processes.iter().enumerate() {
            match process.phase {
                Phase::Idle => {
                    if system.holder.is_none() && (system.committed < self.commits || spent.aborts < self.aborts) {
                        actions.push(Action::Begin(at));
                    }
                    if process.wants {
                        actions.push(Action::Note(at));
                    }
                }
                Phase::Writing => {
                    if system.committed < self.commits {
                        actions.push(Action::Commit(at));
                    }
                    if spent.aborts < self.aborts {
                        actions.push(Action::Abort(at));
                    }
                }
                Phase::Syncing { .. } => actions.push(Action::Synced(at)),
                Phase::Looking { .. } => actions.push(Action::Look(at)),
                Phase::Trying { .. } => actions.push(Action::Try(at)),
                Phase::Vouching { .. } => actions.push(Action::Vouch(at)),
                Phase::Letting { .. } => actions.push(Action::LetGo(at)),
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Begin(at) => {
                system.holder = Some(at);
                system.processes[at].phase = Phase::Writing;
            }
            Action::Commit(at) => {
                system.records.push(Record { kind: Kind::Commit, carries: system.durable, written: false });
                system.committed += 1;
                system.holder = None;
                system.processes[at] = Process { phase: self.let_go(Some(self.looks())), wants: true };
            }
            Action::Abort(at) => {
                system.holder = None;
                system.processes[at].phase = self.let_go(Some(self.looks()));
            }
            Action::Note(at) => {
                let (commits, records) = (system.committed, system.records.len() as u8);
                system.processes[at] = Process { phase: Phase::Syncing { commits, records }, wants: false };
            }
            Action::Synced(at) => {
                let Phase::Syncing { commits, records } = system.processes[at].phase else { unreachable!() };
                for record in system.records.iter_mut().take(usize::from(records)) {
                    record.written = true;
                }
                system.durable = system.durable.max(commits);
                system.processes[at].phase =
                    if self.protocol.vouched_once_idle { Phase::Looking { left: self.looks() } } else { Phase::Idle };
            }
            Action::Look(at) => {
                let Phase::Looking { left } = system.processes[at].phase else { unreachable!() };
                system.processes[at].phase = if self.wanted(&system) { Phase::Trying { left } } else { Phase::Idle };
            }
            Action::Try(at) => {
                let Phase::Trying { left } = system.processes[at].phase else { unreachable!() };
                system.processes[at].phase = if system.holder.is_none() {
                    system.holder = Some(at);
                    Phase::Vouching { left }
                } else {
                    // Whoever holds it looks again once it lets go.
                    Phase::Idle
                };
            }
            Action::Vouch(at) => {
                let Phase::Vouching { left } = system.processes[at].phase else { unreachable!() };
                if self.wanted(&system) {
                    system.records.push(Record { kind: Kind::Vouch, carries: system.durable, written: false });
                }
                system.processes[at].phase = Phase::Letting { left };
            }
            Action::LetGo(at) => {
                let Phase::Letting { left } = system.processes[at].phase else { unreachable!() };
                system.holder = None;
                system.processes[at].phase = self.let_go(left.checked_sub(1));
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, _: &System, _: &Action, _: &System) -> Ghost {
        *ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        if let Action::Abort(_) = action {
            spent.aborts += 1;
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Idle, Kind, Phase, State};

    /// What a reader takes as synced is written back.
    pub fn what_a_reader_takes_as_synced_is(model: &Idle, state: &State) -> bool {
        state.system.records.iter().take(model.read_to(&state.system)).all(|record| record.written)
    }

    /// Every vouching record carries every commit before it.
    pub fn a_vouching_record_carries_every_commit_before_it(state: &State) -> bool {
        let mut commits = 0;
        state.system.records.iter().all(|record| {
            commits += u8::from(record.kind == Kind::Commit);
            record.kind == Kind::Commit || record.carries == commits
        })
    }

    /// No vouching record carries what the record before it does: one is appended for each durable number at most.
    pub fn no_record_vouches_for_what_the_one_before_did(state: &State) -> bool {
        state.system.records.windows(2).all(|two| two[1].kind == Kind::Commit || two[1].carries > two[0].carries)
    }

    /// Where every process has nothing more to do, every commit is durable and the last record says so: a reader
    /// takes as synced every record but the last, if it vouches, and reads that one again.
    pub fn every_commit_durable_is_vouched_for(state: &State) -> bool {
        let system = &state.system;
        system.durable == system.committed && system.last_carries() == system.durable
    }

    /// A process found the writer lock held when it tried it to vouch.
    pub fn a_try_found_the_lock_held(state: &State) -> bool {
        let system = &state.system;
        system.holder.is_some()
            && system
                .processes
                .iter()
                .enumerate()
                .any(|(at, process)| matches!(process.phase, Phase::Trying { .. }) && system.holder != Some(at))
    }

    /// Two vouching records were appended.
    pub fn two_vouching_records(state: &State) -> bool {
        state.system.records.iter().filter(|record| record.kind == Kind::Vouch).count() >= 2
    }
}

#[cfg(test)]
mod tests {
    use super::{Idle, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: Idle = Idle { protocol: Protocol::DESIGN, commits: 3, aborts: 1, looks: None };

    fn check(model: &Idle) -> Check<'_, Idle> {
        Check::new(model)
            .may_end(|_| true)
            .limit(20_000_000)
            .always("what a reader takes as synced is", move |state| {
                holds::what_a_reader_takes_as_synced_is(model, state)
            })
            .always(
                "a vouching record carries every commit before it",
                holds::a_vouching_record_carries_every_commit_before_it,
            )
            .always(
                "no record vouches for what the one before it did",
                holds::no_record_vouches_for_what_the_one_before_did,
            )
            .ends("every commit durable is vouched for", holds::every_commit_durable_is_vouched_for)
    }

    fn broken(protocol: Protocol, looks: Option<u8>) -> (&'static str, usize) {
        let model = Idle { protocol, looks, ..RUN };
        let report = check(&model).run();
        let Finding::Broken { property, trace } = &report.finding else { panic!("{report}") };
        (property, trace.steps.len())
    }

    #[test]
    fn an_idle_writer_vouches_for_every_commit_once_and_a_reader_takes_nothing_unsynced() {
        let report = check(&RUN)
            .sometimes("a try found the lock held", holds::a_try_found_the_lock_held)
            .sometimes("two vouching records", holds::two_vouching_records)
            .run();
        report.assert_holds();
        eprintln!("idle: design: {} states, depth {}", report.states, report.depth);
    }

    /// One size up, where one process may be left the record by more syncs than at three commits.
    #[test]
    fn an_idle_writer_vouches_for_every_commit_once_at_four_commits_and_two_aborts() {
        let model = Idle { commits: 4, aborts: 2, ..RUN };
        let report = check(&model).run();
        report.assert_holds();
        eprintln!("idle: design at four commits: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn without_vouching_an_idle_writer_leaves_its_commits_unvouched() {
        let (property, steps) = broken(Protocol { vouched_once_idle: false, ..Protocol::DESIGN }, RUN.looks);
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken without vouching, in {steps} steps");
    }

    #[test]
    fn a_record_appended_before_every_commit_is_durable_carries_less_than_the_commits_before_it() {
        let (property, steps) = broken(Protocol { once_every_commit_is_durable: false, ..Protocol::DESIGN }, RUN.looks);
        assert_eq!(property, "a vouching record carries every commit before it");
        eprintln!("idle: broken appending before every commit is durable, in {steps} steps");
    }

    #[test]
    fn appended_where_a_record_vouches_already_syncs_ending_together_append_one_each() {
        let (property, steps) = broken(Protocol { only_where_none_vouches: false, ..Protocol::DESIGN }, RUN.looks);
        assert_eq!(property, "no record vouches for what the one before it did");
        eprintln!("idle: broken appending where one vouches, in {steps} steps");
    }

    #[test]
    fn a_reader_that_takes_the_record_for_itself_takes_bytes_not_synced() {
        let (property, steps) =
            broken(Protocol { taken_for_the_commits_before_it: false, ..Protocol::DESIGN }, RUN.looks);
        assert_eq!(property, "what a reader takes as synced is");
        eprintln!("idle: broken taking the record for itself, in {steps} steps");
    }

    #[test]
    fn a_holder_that_does_not_look_again_leaves_a_sync_that_found_it_held_unvouched() {
        let (property, steps) = broken(Protocol { looked_at_again_once_let_go: false, ..Protocol::DESIGN }, RUN.looks);
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken not looking again once let go, in {steps} steps");
    }

    #[test]
    fn a_process_that_vouches_and_looks_no_more_leaves_a_sync_that_ended_meanwhile_unvouched() {
        let (property, steps) = broken(Protocol::DESIGN, Some(0));
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken looking no more after a hold to vouch, in {steps} steps");
    }

    /// Found by the design run when it counted one look: a process vouched, looked again and took the lock again, a
    /// sync found it held, and it let go with no look left.
    #[test]
    fn a_process_that_looks_again_a_counted_number_of_times_leaves_the_sync_after_the_last_unvouched() {
        let (property, steps) = broken(Protocol::DESIGN, Some(1));
        assert_eq!(property, "every commit durable is vouched for");
        eprintln!("idle: broken counting one look, in {steps} steps");
    }
}
