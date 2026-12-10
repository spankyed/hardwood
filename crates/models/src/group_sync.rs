//! Who syncs while a sync is in flight: one sync of the journal at a time across processes, the next for everything
//! committed since, so that a commit waited for is answered in under two syncs however many processes wait (D3b).
//!
//! What was built before this answers a process waiting for durability by a sync of its own, outside the writer
//! lock, and one that a sync in flight does not cover starts another. A drive takes full syncs one after another,
//! so four processes each committing and waiting are answered a sync each, in turn, each waiting for the other three
//! (hardwood-performance, 236 commits a second between four, about one a sync). The rules modelled:
//!
//! - **One sync at a time.** A process that waits for its commit to be durable and finds the durable number short
//!   of it tries the sync lock, and between tries looks at the durable number again: a lock the system lets go of
//!   when its holder dies, as every lock across processes is, and one that belongs to the open, so that two opens in
//!   one process are two holders (`os.lock-belongs-to-its-open`).
//! - **It is tried, never waited for in a call.** A process blocked in a lock call sees nothing until the system
//!   gives it the lock, and no system's file lock is given first come: a waiter a sync has answered would wait on
//!   for the lock behind each new committer. Tried, the waiter is answered by any sync that covers it.
//! - **It looks again under the lock.** The sync it waited behind may have covered its commit: if the durable number
//!   has come to it, it lets the lock go and syncs nothing.
//! - **A sync notes everything committed as it begins**, not only the commit of the process that makes it: so the
//!   next sync after one in flight covers every commit made before it began, whoever made them.
//! - **The durable number is raised only once the sync has returned**, to the most of what it was and what it
//!   noted, and the lock let go after. Whoever lets the sync lock or the writer lock go bumps the wake word after it
//!   has, never before, and wakes its sleepers: a waiter woken by the bump finds the lock free. A commit's publish
//!   wakes nobody under the writer lock; its let go, which follows, does. The word is not modelled: a waiter here
//!   tries whenever a lock is free, which that order makes true of a woken one, and a sleep the word did not end
//!   ends by its bound.
//! - **A waiter waits for its own commit**, not the newest as it began to wait: a sync that covers it answers it,
//!   though commits were made after.
//! - **The writer lock comes before the sync lock, never after.** A process whose write is open holds the writer
//!   lock as it waits for the sync lock; a process that must append again before it can note (it cannot vouch for
//!   a record, or its session's epoch is not begun) needs the writer lock to do it. A holder of the sync lock that
//!   finds it needs the writer lock lets the sync lock go, takes the writer lock, and tries the sync lock again
//!   under it: so nobody holding the sync lock waits for the writer lock, and the two are never waited for in both
//!   orders. The writer lock is tried too, looking between tries, and never waited for in a call: a sync another
//!   makes meanwhile may cover the commit, and the waiter is answered.
//! - **A checkpoint takes the sync lock** as a waiter does, holding no writer lock, so that commits go on while the
//!   data file syncs, and syncs the data file and then the journal under it: its syncs are in flight one at a time
//!   with everybody's. Its journal sync notes everything committed as it begins, as any does, and raises the durable
//!   number. It lets the sync lock go, appends its record under the writer lock alone, and takes the sync lock again
//!   to sync the record. That sync notes everything committed as any does, and raises the durable number once it has
//!   returned, so that commits made while the data file synced and while the record waited for the writer lock are
//!   answered by it; where it cannot vouch for what lies before the record, it syncs the record alone, which the run
//!   allows as often as a holder finds it must append again. Its sync of the data file, and of a record alone, are its
//!   own: a waiter behind one waits for it beside the syncs of the journal it is counted in.
//!
//! The drive here completes the syncs in it in any order: nothing here rests on a drive taking them one after
//! another, though that is what makes several in flight cost each waiter a sync for each one ahead of it. A sync
//! covers what was committed before it began. A process dies at any step, with its sync, if it has one in flight,
//! still completing in the drive, and nobody publishing it. The system lets the locks go as their holder dies, so a
//! sync the dead began may still be in the drive as the next holder begins its own. What a death costs is said
//! exactly: of the syncs in the drive at most one is a living process's, and a wait is allowed one short sync more
//! for each sync of the dead's in the drive as it began and each process that dies syncing while it waits.
//!
//! What it leaves out: whose sync vouches for a record (`vouch.rs`: here a holder finds once, at most, that it
//! cannot), a sync that fails (`failed_sync.rs`, `poison.rs`), segments (one stands for them), what a commit holds,
//! and a close, which syncs as a waiter does. A waiter starved of the lock by others for ever is a run without end
//! that a bounded run of commits cannot hold: what is held instead is that a waiter whose commit is durable is in
//! no call it cannot leave.

use crate::explore::{Parted, Whole};

/// The processes, or opens: each holds locks of its own.
pub const PROCESSES: usize = 3;

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)]
pub struct Protocol {
    /// A sync is begun only under the sync lock, so one is in flight at a time.
    pub one_sync_at_a_time: bool,
    /// The sync lock is tried, and the durable number looked at between tries, and never waited for in a call.
    pub tries_the_lock: bool,
    /// A process that takes the sync lock looks at the durable number again, and syncs nothing if it has come to its
    /// commit.
    pub looks_again_under_the_lock: bool,
    /// A sync notes every commit made as it begins, and not only the commit of the process that makes it.
    pub notes_everything_committed: bool,
    /// The durable number is raised once the sync has returned, and not as it begins.
    pub raised_after_the_sync: bool,
    /// Once a sync of a dead process's has completed, a sync is still begun only under the lock. Taken out, the
    /// drive holds two living processes' syncs with one death behind them, which a bound counting deaths over the
    /// run would let pass and the bound on living syncs does not.
    pub the_lock_after_a_dead_sync: bool,
    /// A holder of the sync lock that needs the writer lock lets the sync lock go before it waits for it.
    pub writer_before_sync: bool,
    /// A checkpoint syncs under the sync lock.
    pub checkpoint_takes_the_sync_lock: bool,
    /// A waiter that must take the writer lock to append again tries it, looking between tries, and is never blocked
    /// in a call for it: one whose commit a sync covers meanwhile is answered.
    pub tries_the_writer_lock: bool,
    /// A checkpoint's sync of its record notes everything committed, as any sync of the journal does, and raises the
    /// durable number once it has returned; where it cannot vouch for what lies before, it syncs the record alone.
    pub the_record_notes: bool,
}

impl Protocol {
    /// The design.
    pub const DESIGN: Protocol = Protocol {
        one_sync_at_a_time: true,
        tries_the_lock: true,
        looks_again_under_the_lock: true,
        notes_everything_committed: true,
        raised_after_the_sync: true,
        the_lock_after_a_dead_sync: true,
        writer_before_sync: true,
        checkpoint_takes_the_sync_lock: true,
        tries_the_writer_lock: true,
        the_record_notes: true,
    };

    /// What was built before D3b: every process that waits syncs for itself, and so does a checkpoint, there being
    /// no sync lock.
    pub const BEFORE: Protocol = Protocol {
        one_sync_at_a_time: false,
        checkpoint_takes_the_sync_lock: false,
        tries_the_writer_lock: false,
        the_record_notes: false,
        ..Protocol::DESIGN
    };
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
    /// Times a holder of the sync lock finds it must append again before it can note.
    pub unvouched: u8,
    /// Checkpoints taken.
    pub checkpoints: u8,
}

/// Where a checkpoint is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Checkpoint {
    /// Trying the sync lock.
    Wants,
    /// Holding the sync lock.
    Locked,
    /// Its sync of the data file is in the drive.
    Data,
    /// Its sync of the data file has returned.
    DataDone,
    /// Its sync of the journal, which noted this, is in the drive.
    Journal(u8),
    /// Its sync of the journal, which noted this, has returned.
    JournalDone(u8),
    /// The durable number raised and the sync lock let go, waiting for the writer lock to append its record.
    Appending,
    /// Its record appended and the writer lock let go, trying the sync lock to sync it.
    Appended,
    /// Its sync of the record, which noted this or nothing, is in the drive.
    Record(Option<u8>),
    /// Its sync of the record, which noted this or nothing, has returned.
    RecordDone(Option<u8>),
}

/// Where a process is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Process {
    /// Not waiting for anything.
    Idle,
    /// Waiting for its commit to be durable, trying the sync lock and looking between tries.
    Waiting {
        /// The commit it waits for.
        commit: u8,
        /// It must take the writer lock before the sync lock, to append again.
        writer_first: bool,
    },
    /// Blocked in a call for the sync lock, which sees nothing until it is given: [`Protocol::tries_the_lock`]
    /// taken out.
    Blocked(u8),
    /// Holding the sync lock, waiting for its commit.
    Locked(u8),
    /// Holding the sync lock and waiting for the writer lock: [`Protocol::writer_before_sync`] taken out.
    LockedForWriter(u8),
    /// Blocked in a call for the writer lock, to append again, which sees nothing until it is given:
    /// [`Protocol::tries_the_writer_lock`] taken out.
    BlockedForWriter(u8),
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
    /// Taking a checkpoint.
    Checkpointing(Checkpoint),
    /// Dead.
    Dead,
}

impl Process {
    /// The commit it waits for, if it waits.
    #[must_use]
    pub fn waits_for(self) -> Option<u8> {
        match self {
            Process::Waiting { commit, .. }
            | Process::Blocked(commit)
            | Process::Locked(commit)
            | Process::LockedForWriter(commit)
            | Process::BlockedForWriter(commit)
            | Process::Syncing { commit, .. }
            | Process::Synced { commit, .. } => Some(commit),
            Process::Idle | Process::Checkpointing(_) | Process::Dead => None,
        }
    }

    /// Its sync of the journal is in the drive.
    #[must_use]
    pub fn syncs_the_journal(self) -> bool {
        matches!(
            self,
            Process::Syncing { .. } | Process::Checkpointing(Checkpoint::Journal(_) | Checkpoint::Record(Some(_)))
        )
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
    pub sync: Option<u8>,
    /// Who holds the writer lock.
    pub writer: Option<u8>,
    /// The syncs in the drive: who began each, and what it noted of the journal, or none for a sync of the data file.
    pub drive: Vec<(u8, Option<u8>)>,
    /// The processes.
    pub processes: [Process; PROCESSES],
    /// A sync of a dead process's has completed: kept only where [`Protocol::the_lock_after_a_dead_sync`] is taken
    /// out, so the design's states are not doubled by it.
    pub dead_sync_completed: bool,
}

impl System {
    /// Let go of every lock the process holds.
    fn let_go(&mut self, who: u8) {
        if self.sync == Some(who) {
            self.sync = None;
        }
        if self.writer == Some(who) {
            self.writer = None;
        }
    }
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Ghost {
    /// For each process that waits, the syncs of the journal that completed since its wait began and did not cover
    /// its commit.
    pub short: [u8; PROCESSES],
    /// For each process that waits, the short syncs its wait is allowed past the one: a sync of the dead's in the
    /// drive as its wait began, and a process that died syncing while it waited, each one.
    pub allowed: [u8; PROCESSES],
    /// The most short syncs any process saw.
    pub most_short: u8,
    /// A sync was begun for a waiter that noted nothing past the durable number.
    pub idle_sync: bool,
    /// A process was answered by a sync another process made.
    pub answered_by_another: bool,
    /// The drive held two syncs at once.
    pub two_in_flight: bool,
    /// Processes that died with a sync of the journal of theirs in the drive.
    pub died_syncing: u8,
    /// A holder of the sync lock let it go to take the writer lock.
    pub let_go_for_the_writer: bool,
    /// A waiter saw a checkpoint's own sync complete, of the data file or of its record.
    pub behind_a_checkpoint: bool,
    /// A waiter's commit was covered by a checkpoint's sync of its record.
    pub answered_by_a_record: bool,
}

/// How much of the run is spent.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    /// Commits made.
    pub commits: u8,
    /// Processes dead.
    pub deaths: u8,
    /// Holders that found they must append again.
    pub unvouched: u8,
    /// Checkpoints begun.
    pub checkpoints: u8,
}

/// A state of the model, whole.
pub type State = Whole<System, Ghost, Spent>;

/// One thing that happens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// The process commits, and waits for its commit to be durable.
    Commits(u8),
    /// The process commits in a write it keeps open, holding the writer lock, and waits for its commit to be durable.
    CommitsHolding(u8),
    /// The process finds the durable number come to its commit, and is answered.
    Answered(u8),
    /// The process takes the writer lock.
    TakesWriter(u8),
    /// The process takes the sync lock.
    Takes(u8),
    /// The process blocks in a call for the sync lock.
    Blocks(u8),
    /// The process blocks in a call for the writer lock, to append again.
    BlocksForWriter(u8),
    /// The process, holding the lock, finds its commit durable and lets the lock go.
    LetsGo(u8),
    /// The process, holding the sync lock, finds it must append again before it can note.
    Unvouched(u8),
    /// The process begins a sync.
    Begins(u8),
    /// The drive completes the sync at this place in it.
    Completes(u8),
    /// The process raises the durable number to what its sync noted, lets the lock go, and is answered.
    Raises(u8),
    /// The process begins a checkpoint.
    Checkpoints(u8),
    /// The checkpoint takes the sync lock.
    CheckpointTakes(u8),
    /// The checkpoint begins its sync of the data file.
    SyncsData(u8),
    /// The checkpoint begins its sync of the journal.
    SyncsJournal(u8),
    /// The checkpoint raises the durable number and lets the sync lock go.
    CheckpointRaises(u8),
    /// The checkpoint takes the writer lock, appends its record, and lets it go.
    CheckpointAppends(u8),
    /// The checkpoint takes the sync lock and begins its sync of the record, noting everything committed if the
    /// protocol has it.
    SyncsRecord(u8),
    /// The checkpoint takes the sync lock and begins its sync of the record alone, finding it cannot vouch for what
    /// lies before it.
    SyncsRecordAlone(u8),
    /// The checkpoint lets the sync lock go, done.
    CheckpointEnds(u8),
    /// The process dies.
    Dies(u8),
}

impl Action {
    /// The process whose step it is.
    #[must_use]
    pub fn of(self) -> Option<u8> {
        match self {
            Action::Commits(who)
            | Action::CommitsHolding(who)
            | Action::Answered(who)
            | Action::TakesWriter(who)
            | Action::Takes(who)
            | Action::Blocks(who)
            | Action::BlocksForWriter(who)
            | Action::LetsGo(who)
            | Action::Unvouched(who)
            | Action::Begins(who)
            | Action::Raises(who)
            | Action::Checkpoints(who)
            | Action::CheckpointTakes(who)
            | Action::SyncsData(who)
            | Action::SyncsJournal(who)
            | Action::CheckpointRaises(who)
            | Action::CheckpointAppends(who)
            | Action::SyncsRecord(who)
            | Action::SyncsRecordAlone(who)
            | Action::CheckpointEnds(who)
            | Action::Dies(who) => Some(who),
            Action::Completes(_) => None,
        }
    }

    /// The process begins something of its own accord: not a step it must take.
    #[must_use]
    pub fn begins_of_its_accord(self) -> bool {
        matches!(self, Action::Commits(_) | Action::CommitsHolding(_) | Action::Checkpoints(_) | Action::Dies(_))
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
            sync: None,
            writer: None,
            drive: Vec::new(),
            processes: [Process::Idle; PROCESSES],
            dead_sync_completed: false,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let protocol = self.protocol;
        let mut actions = Vec::new();
        for at in 0..system.drive.len() {
            actions.push(Action::Completes(u8::try_from(at).expect("a few")));
        }
        for who in 0..PROCESSES as u8 {
            let process = system.processes[usize::from(who)];
            match process {
                Process::Idle => {
                    if system.writer.is_none() && spent.commits < self.commits {
                        actions.push(Action::Commits(who));
                        actions.push(Action::CommitsHolding(who));
                    }
                    if spent.checkpoints < self.checkpoints {
                        actions.push(Action::Checkpoints(who));
                    }
                }
                Process::Dead => {}
                Process::Waiting { commit, writer_first } => {
                    if system.durable >= commit {
                        actions.push(Action::Answered(who));
                    }
                    if writer_first {
                        if !protocol.tries_the_writer_lock {
                            actions.push(Action::BlocksForWriter(who));
                        } else if system.writer.is_none() {
                            actions.push(Action::TakesWriter(who));
                        }
                    } else if !protocol.one_sync_at_a_time || system.dead_sync_completed {
                        actions.push(Action::Begins(who));
                    } else if !protocol.tries_the_lock {
                        actions.push(Action::Blocks(who));
                    } else if system.sync.is_none() {
                        actions.push(Action::Takes(who));
                    }
                }
                Process::Blocked(_) => {
                    if system.sync.is_none() {
                        actions.push(Action::Takes(who));
                    }
                }
                Process::Locked(commit) => {
                    if protocol.looks_again_under_the_lock && system.durable >= commit {
                        actions.push(Action::LetsGo(who));
                    } else {
                        actions.push(Action::Begins(who));
                        if system.writer != Some(who) && spent.unvouched < self.unvouched {
                            actions.push(Action::Unvouched(who));
                        }
                    }
                }
                Process::LockedForWriter(_) | Process::BlockedForWriter(_) => {
                    if system.writer.is_none() {
                        actions.push(Action::TakesWriter(who));
                    }
                }
                Process::Syncing { .. } => {}
                Process::Synced { .. } => actions.push(Action::Raises(who)),
                Process::Checkpointing(at) => match at {
                    Checkpoint::Wants => {
                        if !protocol.checkpoint_takes_the_sync_lock || system.sync.is_none() {
                            actions.push(Action::CheckpointTakes(who));
                        }
                    }
                    Checkpoint::Locked => actions.push(Action::SyncsData(who)),
                    Checkpoint::DataDone => actions.push(Action::SyncsJournal(who)),
                    Checkpoint::JournalDone(_) => actions.push(Action::CheckpointRaises(who)),
                    Checkpoint::Appending => {
                        if system.writer.is_none() {
                            actions.push(Action::CheckpointAppends(who));
                        }
                    }
                    Checkpoint::Appended => {
                        if !protocol.checkpoint_takes_the_sync_lock || system.sync.is_none() {
                            actions.push(Action::SyncsRecord(who));
                            if protocol.the_record_notes && spent.unvouched < self.unvouched {
                                actions.push(Action::SyncsRecordAlone(who));
                            }
                        }
                    }
                    Checkpoint::RecordDone(_) => actions.push(Action::CheckpointEnds(who)),
                    Checkpoint::Data | Checkpoint::Journal(_) | Checkpoint::Record(_) => {}
                },
            }
            if process != Process::Dead && spent.deaths < self.deaths {
                actions.push(Action::Dies(who));
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let protocol = self.protocol;
        let mut system = system.clone();
        let at = |who: u8| usize::from(who);
        match *action {
            Action::Commits(who) | Action::CommitsHolding(who) => {
                system.committed += 1;
                if matches!(action, Action::CommitsHolding(_)) {
                    system.writer = Some(who);
                }
                system.processes[at(who)] = Process::Waiting { commit: system.committed, writer_first: false };
            }
            Action::Answered(who) | Action::LetsGo(who) => {
                system.let_go(who);
                system.processes[at(who)] = Process::Idle;
            }
            Action::TakesWriter(who) => {
                system.writer = Some(who);
                system.processes[at(who)] = match system.processes[at(who)] {
                    Process::Waiting { commit, .. } => Process::Waiting { commit, writer_first: false },
                    Process::LockedForWriter(commit) => Process::Locked(commit),
                    Process::BlockedForWriter(commit) => Process::Waiting { commit, writer_first: false },
                    other => unreachable!("{other:?} takes no writer lock"),
                };
            }
            Action::Takes(who) => {
                let commit = system.processes[at(who)].waits_for().expect("it waits");
                system.sync = Some(who);
                system.processes[at(who)] = Process::Locked(commit);
            }
            Action::Blocks(who) => {
                let commit = system.processes[at(who)].waits_for().expect("it waits");
                system.processes[at(who)] = Process::Blocked(commit);
            }
            Action::BlocksForWriter(who) => {
                let commit = system.processes[at(who)].waits_for().expect("it waits");
                system.processes[at(who)] = Process::BlockedForWriter(commit);
            }
            Action::Unvouched(who) => {
                let commit = system.processes[at(who)].waits_for().expect("it waits");
                system.processes[at(who)] = if protocol.writer_before_sync {
                    system.sync = None;
                    Process::Waiting { commit, writer_first: true }
                } else {
                    Process::LockedForWriter(commit)
                };
            }
            Action::Begins(who) => {
                let commit = system.processes[at(who)].waits_for().expect("it waits");
                let noted = if protocol.notes_everything_committed { system.committed } else { commit };
                system.drive.push((who, Some(noted)));
                if !protocol.raised_after_the_sync {
                    system.durable = system.durable.max(noted);
                }
                system.processes[at(who)] = Process::Syncing { commit, noted };
            }
            Action::Completes(place) => {
                let (who, noted) = system.drive.remove(usize::from(place));
                if let Some(noted) = noted {
                    system.medium = system.medium.max(noted);
                }
                system.processes[at(who)] = match system.processes[at(who)] {
                    Process::Syncing { commit, noted } => Process::Synced { commit, noted },
                    Process::Checkpointing(Checkpoint::Data) => Process::Checkpointing(Checkpoint::DataDone),
                    Process::Checkpointing(Checkpoint::Journal(noted)) => {
                        Process::Checkpointing(Checkpoint::JournalDone(noted))
                    }
                    Process::Checkpointing(Checkpoint::Record(noted)) => {
                        Process::Checkpointing(Checkpoint::RecordDone(noted))
                    }
                    Process::Dead => {
                        if !protocol.the_lock_after_a_dead_sync && noted.is_some() {
                            system.dead_sync_completed = true;
                        }
                        Process::Dead
                    }
                    other => unreachable!("{other:?} has no sync in the drive"),
                };
            }
            Action::Raises(who) => {
                let Process::Synced { noted, .. } = system.processes[at(who)] else {
                    unreachable!("its sync returned")
                };
                system.durable = system.durable.max(noted);
                system.let_go(who);
                system.processes[at(who)] = Process::Idle;
            }
            Action::Checkpoints(who) => {
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Wants);
            }
            Action::CheckpointTakes(who) => {
                if protocol.checkpoint_takes_the_sync_lock {
                    system.sync = Some(who);
                }
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Locked);
            }
            Action::SyncsData(who) => {
                system.drive.push((who, None));
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Data);
            }
            Action::SyncsJournal(who) => {
                let noted = system.committed;
                system.drive.push((who, Some(noted)));
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Journal(noted));
            }
            Action::CheckpointRaises(who) => {
                let Process::Checkpointing(Checkpoint::JournalDone(noted)) = system.processes[at(who)] else {
                    unreachable!("its syncs returned")
                };
                system.durable = system.durable.max(noted);
                system.let_go(who);
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Appending);
            }
            Action::CheckpointAppends(who) => {
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Appended);
            }
            Action::SyncsRecord(who) | Action::SyncsRecordAlone(who) => {
                if protocol.checkpoint_takes_the_sync_lock {
                    system.sync = Some(who);
                }
                let notes = protocol.the_record_notes && matches!(action, Action::SyncsRecord(_));
                let noted = notes.then_some(system.committed);
                system.drive.push((who, noted));
                system.processes[at(who)] = Process::Checkpointing(Checkpoint::Record(noted));
            }
            Action::CheckpointEnds(who) => {
                if let Process::Checkpointing(Checkpoint::RecordDone(Some(noted))) = system.processes[at(who)] {
                    system.durable = system.durable.max(noted);
                }
                system.let_go(who);
                system.processes[at(who)] = Process::Idle;
            }
            Action::Dies(who) => {
                // The system lets go of what the dead held; a sync it began goes on in the drive.
                system.let_go(who);
                system.processes[at(who)] = Process::Dead;
            }
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        let dead = |system: &System, of: u8| system.processes[usize::from(of)] == Process::Dead;
        match *action {
            Action::Commits(who) | Action::CommitsHolding(who) => {
                ghost.short[usize::from(who)] = 0;
                let behind = before.drive.iter().filter(|(of, noted)| noted.is_some() && dead(before, *of));
                ghost.allowed[usize::from(who)] = u8::try_from(behind.count()).expect("a few");
            }
            Action::Dies(who) => {
                if before.processes[usize::from(who)].syncs_the_journal() {
                    ghost.died_syncing += 1;
                    for waiter in 0..PROCESSES {
                        if waiter != usize::from(who) && before.processes[waiter].waits_for().is_some() {
                            ghost.allowed[waiter] += 1;
                        }
                    }
                }
            }
            Action::Begins(_) => {
                let (_, noted) = *after.drive.last().expect("it is in the drive");
                ghost.idle_sync |= noted.is_some_and(|noted| noted <= before.durable);
                ghost.two_in_flight |= after.drive.len() > 1;
            }
            Action::SyncsData(_) | Action::SyncsJournal(_) | Action::SyncsRecord(_) | Action::SyncsRecordAlone(_) => {
                ghost.two_in_flight |= after.drive.len() > 1;
            }
            Action::Completes(place) => {
                let (of, noted) = before.drive[usize::from(place)];
                let a_record =
                    matches!(before.processes[usize::from(of)], Process::Checkpointing(Checkpoint::Record(_)));
                for who in 0..PROCESSES {
                    let Some(commit) = after.processes[who].waits_for() else { continue };
                    match noted {
                        Some(noted) if noted < commit => {
                            ghost.short[who] += 1;
                            ghost.most_short = ghost.most_short.max(ghost.short[who]);
                        }
                        Some(_) => ghost.answered_by_a_record |= a_record && commit > before.durable,
                        None => ghost.behind_a_checkpoint = true,
                    }
                }
            }
            Action::Unvouched(_) => ghost.let_go_for_the_writer = true,
            // Answered with no sync of its own: by one another process made.
            Action::Answered(_) | Action::LetsGo(_) => ghost.answered_by_another = true,
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commits(_) | Action::CommitsHolding(_) => spent.commits += 1,
            Action::Dies(_) => spent.deaths += 1,
            Action::Unvouched(_) | Action::SyncsRecordAlone(_) => spent.unvouched += 1,
            Action::Checkpoints(_) => spent.checkpoints += 1,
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

    /// Of the syncs in the drive, the journal's and the data file's, at most one is a living process's: the system
    /// lets go of the lock as its holder dies, and only the dead's sync may still be in the drive beside the next
    /// holder's.
    pub fn one_sync_in_flight(state: &State) -> bool {
        let living =
            state.system.drive.iter().filter(|(of, _)| state.system.processes[usize::from(*of)] != Process::Dead);
        living.count() <= 1
    }

    /// No sync is begun for a waiter that notes nothing past the durable number.
    pub fn no_sync_for_nothing(state: &State) -> bool {
        !state.ghost.idle_sync
    }

    /// A process that waits sees at most one sync of the journal complete that does not cover its commit, but for one
    /// more for each sync of the dead's in the drive as its wait began and each process that died syncing while it
    /// waited: it is answered in under two syncs of the journal, however many processes wait.
    pub fn answered_in_under_two_syncs(state: &State) -> bool {
        (0..PROCESSES).all(|who| state.ghost.short[who] <= 1 + state.ghost.allowed[who])
    }

    /// No process whose commit is durable is in a call it cannot leave until it is given a lock.
    pub fn a_durable_waiter_is_free(state: &State) -> bool {
        state.system.processes.iter().all(|process| match process {
            Process::Blocked(commit) | Process::BlockedForWriter(commit) => *commit > state.system.durable,
            _ => true,
        })
    }

    /// The process is at something: waiting, syncing, or checkpointing.
    pub fn busy(who: usize) -> impl Fn(&State) -> bool {
        move |state| !matches!(state.system.processes[who], Process::Idle | Process::Dead)
    }

    /// The process is at nothing: done, or dead.
    pub fn is_done(who: usize) -> impl Fn(&State) -> bool {
        move |state| matches!(state.system.processes[who], Process::Idle | Process::Dead)
    }

    /// Every process is done or dead, and the drive is empty.
    pub fn at_rest(state: &State) -> bool {
        state.system.drive.is_empty()
            && (0..PROCESSES).all(|who| matches!(state.system.processes[who], Process::Idle | Process::Dead))
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, Checkpoint, GroupSync, PROCESSES, Process, Protocol, holds};
    use crate::explore::{Check, Finding};

    const RUN: GroupSync =
        GroupSync { protocol: Protocol::DESIGN, commits: 5, deaths: 2, unvouched: 1, checkpoints: 1 };

    const NAMES: [&str; PROCESSES] = [
        "the first process, once at something, is done or dies",
        "the second process, once at something, is done or dies",
        "the third process, once at something, is done or dies",
    ];

    /// The properties asked of every run, and runs fair to the drive and to each process's own steps, and to nothing
    /// more: no lock is given to a process that waits for it but as it is free when it tries.
    fn asked(model: &GroupSync) -> Check<'_, GroupSync> {
        let mut check = Check::new(model)
            .may_end(holds::at_rest)
            .limit(40_000_000)
            .always("the durable number is on the medium", holds::durable_is_on_the_medium)
            .always("one sync is in flight at a time", holds::one_sync_in_flight)
            .always("no sync is begun for nothing", holds::no_sync_for_nothing)
            .always("a commit waited for is answered in under two syncs", holds::answered_in_under_two_syncs)
            .always("a waiter whose commit is durable is in no call it cannot leave", holds::a_durable_waiter_is_free)
            .fair(|action| matches!(action, Action::Completes(_)));
        for who in 0..PROCESSES as u8 {
            check = check.fair(move |action| action.of() == Some(who) && !action.begins_of_its_accord());
            check = check.leads_to(
                NAMES[usize::from(who)],
                holds::busy(usize::from(who)),
                holds::is_done(usize::from(who)),
            );
        }
        check
    }

    fn broken(name: &str, model: GroupSync, property: &str) {
        let report = asked(&model).run();
        let Finding::Broken { property: broke, trace } = &report.finding else { panic!("{name}: {report}") };
        assert_eq!(*broke, property, "{name}");
        eprintln!("group_sync: {name}: broken in {} steps", trace.steps.len());
    }

    fn with(protocol: Protocol) -> GroupSync {
        GroupSync { protocol, ..RUN }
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
            .sometimes("a holder of the writer lock tries the sync lock another holds", |state| {
                let system = &state.system;
                system.writer.is_some_and(|who| {
                    matches!(system.processes[usize::from(who)], Process::Waiting { .. })
                        && system.sync.is_some_and(|holder| holder != who)
                })
            })
            .sometimes("a holder of the sync lock lets it go for the writer lock", |state| {
                state.ghost.let_go_for_the_writer
            })
            .sometimes("a waiter sees a checkpoint's own sync", |state| state.ghost.behind_a_checkpoint)
            .sometimes("a waiter's commit is covered by a checkpoint's sync of its record", |state| {
                state.ghost.answered_by_a_record
            })
            .sometimes("a checkpoint syncs the data file while another process holds the writer lock", |state| {
                let system = &state.system;
                system.processes.iter().enumerate().any(|(who, process)| {
                    *process == Process::Checkpointing(Checkpoint::Data)
                        && system.writer.is_some_and(|writer| usize::from(writer) != who)
                })
            })
            .run();
        report.assert_holds();
        eprintln!("group_sync: design: {} states, depth {}", report.states, report.depth);
    }

    /// The design over a larger run than `RUN`, asked all the same, with room for more states: the reviewer's, run
    /// on a throwaway branch's CI and not kept.
    fn larger(name: &str, model: &GroupSync) {
        let report = asked(model).limit(400_000_000).run();
        report.assert_holds();
        eprintln!("group_sync larger, {name}: holds over {} states, depth {}", report.states, report.depth);
    }

    #[test]
    #[ignore = "larger runs, the reviewer's"]
    fn larger_two_checkpoints_two_unvouched_four_commits() {
        larger("2 checkpoints, 2 unvouched, 4 commits", &GroupSync { checkpoints: 2, unvouched: 2, commits: 4, ..RUN });
    }

    #[test]
    #[ignore = "larger runs, the reviewer's"]
    fn larger_two_checkpoints_two_unvouched_one_death() {
        larger("2 checkpoints, 2 unvouched, 1 death", &GroupSync { checkpoints: 2, unvouched: 2, deaths: 1, ..RUN });
    }

    #[test]
    #[ignore = "larger runs, the reviewer's"]
    fn larger_three_deaths_six_commits() {
        larger("3 deaths, 6 commits", &GroupSync { deaths: 3, commits: 6, ..RUN });
    }

    #[test]
    #[ignore = "larger runs, the reviewer's"]
    fn larger_two_checkpoints_two_deaths_six_commits() {
        larger("2 checkpoints, 6 commits", &GroupSync { checkpoints: 2, commits: 6, ..RUN });
    }

    #[test]
    #[ignore = "larger runs, the reviewer's: with PROCESSES made 4 by the workflow"]
    fn larger_processes_four_commits_one_death() {
        larger(&format!("{PROCESSES} processes, 4 commits, 1 death"), &GroupSync { commits: 4, deaths: 1, ..RUN });
    }

    #[test]
    fn every_process_syncing_for_itself_makes_a_waiter_wait_for_every_sync_ahead_of_it() {
        broken("as built before D3b", with(Protocol::BEFORE), "one sync is in flight at a time");
        let report = Check::new(&with(Protocol::BEFORE))
            .may_end(holds::at_rest)
            .always("a commit waited for is answered in under two syncs", holds::answered_in_under_two_syncs)
            .run();
        let Finding::Broken { trace, .. } = &report.finding else { panic!("before: {report}") };
        eprintln!("group_sync: as built before D3b: a waiter sees two short syncs in {} steps", trace.steps.len());
    }

    #[test]
    fn a_process_that_does_not_look_again_under_the_lock_syncs_for_nothing() {
        let protocol = Protocol { looks_again_under_the_lock: false, ..Protocol::DESIGN };
        broken("no look under the lock", with(protocol), "no sync is begun for nothing");
    }

    #[test]
    fn a_sync_that_notes_only_its_own_commit_leaves_the_next_waiter_behind_another() {
        let protocol = Protocol { notes_everything_committed: false, ..Protocol::DESIGN };
        broken("notes only its own", with(protocol), "a commit waited for is answered in under two syncs");
    }

    #[test]
    fn a_sync_begun_without_the_lock_once_a_dead_sync_completed_is_a_second_living_one_in_flight() {
        let protocol = Protocol { the_lock_after_a_dead_sync: false, ..Protocol::DESIGN };
        broken("no lock after a dead sync", with(protocol), "one sync is in flight at a time");
        // What the tight bound adds: one counting the deaths of the run lets this pass, in the run it was written for,
        // with no checkpoint, whose sync of the data file it never counted.
        let report = Check::new(&GroupSync { protocol, checkpoints: 0, ..RUN })
            .may_end(holds::at_rest)
            .limit(40_000_000)
            .always("no more in flight than one and the deaths", |state| {
                state.system.drive.len() <= 1 + usize::from(state.ghost.died_syncing)
            })
            .run();
        report.assert_holds();
    }

    #[test]
    fn a_durable_number_raised_as_the_sync_begins_runs_past_the_medium() {
        let protocol = Protocol { raised_after_the_sync: false, ..Protocol::DESIGN };
        broken("raised before the sync", with(protocol), "the durable number is on the medium");
    }

    #[test]
    fn a_holder_of_the_sync_lock_that_waits_for_the_writer_lock_is_stuck_with_one_whose_write_is_open() {
        // With no deaths, so that nothing but the locks can move it.
        let protocol = Protocol { writer_before_sync: false, ..Protocol::DESIGN };
        let report = asked(&GroupSync { protocol, deaths: 0, ..RUN }).run();
        let Finding::Stuck { trace } = &report.finding else { panic!("writer after sync: {report}") };
        let last = trace.last();
        assert!(last.system.processes.iter().any(|process| matches!(process, Process::LockedForWriter(_))));
        eprintln!("group_sync: writer after sync: stuck in {} steps", trace.steps.len());
    }

    #[test]
    fn a_checkpoint_that_syncs_without_the_sync_lock_is_a_second_sync_in_flight() {
        let protocol = Protocol { checkpoint_takes_the_sync_lock: false, ..Protocol::DESIGN };
        broken("checkpoint without the lock", with(protocol), "one sync is in flight at a time");
    }

    #[test]
    fn a_waiter_blocked_in_a_call_for_the_lock_is_held_there_after_its_commit_is_durable() {
        let protocol = Protocol { tries_the_lock: false, ..Protocol::DESIGN };
        broken(
            "blocked for the lock",
            with(protocol),
            "a waiter whose commit is durable is in no call it cannot leave",
        );
    }

    /// A record's sync that notes nothing covers no waiter's commit: its waiters wait behind it for nothing, and sync
    /// again after. What the rule is for is reached by the design, and is not by the rule taken out.
    #[test]
    fn a_record_s_sync_that_notes_nothing_answers_no_waiter() {
        let report = asked(&with(Protocol { the_record_notes: false, ..Protocol::DESIGN }))
            .sometimes("a waiter's commit is covered by a checkpoint's sync of its record", |state| {
                state.ghost.answered_by_a_record
            })
            .run();
        let Finding::Unreached { properties } = &report.finding else { panic!("{report}") };
        assert_eq!(properties, &["a waiter's commit is covered by a checkpoint's sync of its record"]);
        eprintln!("group_sync: the record noting nothing: never covers a waiter, over {} states", report.states);
    }

    #[test]
    fn a_waiter_blocked_in_a_call_for_the_writer_lock_to_append_again_is_held_there_after_its_commit_is_durable() {
        let protocol = Protocol { tries_the_writer_lock: false, ..Protocol::DESIGN };
        broken(
            "blocked for the writer lock",
            with(protocol),
            "a waiter whose commit is durable is in no call it cannot leave",
        );
    }
}
