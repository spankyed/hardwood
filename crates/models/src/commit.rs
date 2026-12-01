//! Commit, durability, checkpoint and recovery, with a process dying or the power going at every step.
//!
//! The model follows `docs/design.md`, Commit, durability and recovery, step for step. What it keeps of the system:
//!
//! - **The journal**, as it is in the page cache and as it is on disk, position by position. A sync moves positions
//!   from the first to the second; a power loss keeps any subset of the positions not yet synced, and whatever was
//!   on disk at a position stays there, so a record recovery once discarded can come back.
//! - **The data file**: the newest commit whose pages are all written, in the cache and on disk, and the two
//!   checkpoint metas, in the cache and on disk. A meta being written when the power goes is the old one, the new
//!   one, or torn.
//! - **The lock file**: the in-progress word, the committed, durable and checkpoint sequence numbers. It survives a
//!   death and not a power loss, and recovery never reads it.
//! - **The processes**: one writer at a time (the writer lock), one syncer, one checkpointer, readers that release
//!   output, and recovery. Two checkpointers at once are `checkpoint.rs`.
//!
//! What it leaves out: what a commit holds (a commit is its place in a history), page reuse (`reclaim.rs`), big
//! values (`extents.rs`), a failed sync or write (the design poisons the environment, which ends in the recovery
//! modelled here), and damage to the medium.
//!
//! [`Protocol`] is the design, one field per rule; a rule set to `false` is the design without it, which is how a
//! test shows the rule is needed.

use crate::explore::Model;

/// A commit, numbered as it was appended: 0 is the empty database. An id is never used twice, so it names one
/// commit across every crash, which a sequence number is only claimed to.
pub type Id = u8;

/// A sequence number: the epoch recovery last started, and the commit's place in its history.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Seq {
    /// Advanced by each recovery.
    pub epoch: u8,
    /// One more than the commit before it.
    pub number: u8,
}

/// What a commit was appended as.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Born {
    seq: Seq,
    /// The commit its record is chained to.
    prev: Id,
    /// A large commit: its record carries no operations, so replay cannot make it again.
    barrier: bool,
}

/// One position of the journal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Record(Id),
    /// Part of a record, or nothing that verifies.
    Torn,
}

/// A checkpoint meta: the commit whose roots it holds, which is also the journal position it pairs with, and the
/// epoch it was written in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Meta {
    at: Id,
    epoch: u8,
}

/// The design, one field per rule. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// Commit step 1: the writer sets the in-progress word, and the next writer mends what a dead one left.
    pub in_progress_word: bool,
    /// The next writer discards a torn record at the journal's tail before it appends.
    pub torn_tail_discarded: bool,
    /// A sync publishes as durable the committed sequence number it noted before it began, not the one it finds
    /// when it returns.
    pub sync_publishes_what_it_noted: bool,
    /// A checkpoint installs no meta until the journal is durable through the commit it names.
    pub checkpoint_waits_for_journal: bool,
    /// A checkpoint syncs the data file before it writes its meta.
    pub data_synced_before_meta: bool,
    /// Journal segments are deleted only once the meta that makes them unneeded is synced.
    pub trim_after_meta_synced: bool,
    /// Nothing at or after a large commit is acknowledged durable until a checkpoint at or after it is.
    pub barriers_hold_acknowledgement: bool,
    /// Replay stops at a large commit's record.
    pub replay_stops_at_barrier: bool,
    /// Recovery starts a new epoch.
    pub epochs: bool,
    /// Recovery's checkpoint is synced before the database opens. It carries the new epoch, and the journal it
    /// replaces is trimmed at the open.
    pub recovery_checkpoint_synced_before_open: bool,
    /// Recovery syncs both files before it reads them, so what it reads from the page cache on the boot the
    /// processes died in is what a power loss would leave.
    pub recovery_syncs_first: bool,
    /// A reader releases what it read only once the commit it read is acknowledged durable.
    pub output_gate: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        in_progress_word: true,
        torn_tail_discarded: true,
        sync_publishes_what_it_noted: true,
        checkpoint_waits_for_journal: true,
        data_synced_before_meta: true,
        trim_after_meta_synced: true,
        barriers_hold_acknowledgement: true,
        replay_stops_at_barrier: true,
        epochs: true,
        recovery_checkpoint_synced_before_open: true,
        recovery_syncs_first: true,
        output_gate: true,
    };
}

/// How much may happen in one run: what keeps the model small enough to visit all of.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    /// Commits begun.
    pub commits: u8,
    /// Of those, large ones.
    pub barriers: u8,
    /// Checkpoints begun, recovery's own not counted.
    pub checkpoints: u8,
    /// Deaths of the writer or the checkpointer while other processes live.
    pub deaths: u8,
    /// Times every process dies with the machine still up.
    pub die_alls: u8,
    /// Power losses.
    pub power_losses: u8,
}

/// The database under one protocol and one set of bounds.
#[derive(Clone, Copy, Debug)]
pub struct Database {
    /// The rules in force.
    pub protocol: Protocol,
    /// How much may happen.
    pub bounds: Bounds,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Spent {
    commits: u8,
    barriers: u8,
    checkpoints: u8,
    deaths: u8,
    die_alls: u8,
    power_losses: u8,
}

/// The lock file's shared memory.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Lock {
    in_progress: bool,
    /// The commit whose roots are published.
    committed: Id,
    /// The commit the journal is published as synced through.
    journal_durable: Id,
    /// The commit of the newest checkpoint published as durable, and the meta that holds it.
    checkpoint: Id,
    slot: u8,
    epoch: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    /// Holds the writer lock; the word is set.
    Begun {
        barrier: bool,
    },
    /// Part of its record is in the journal.
    Appending {
        barrier: bool,
    },
    Appended(Id),
    PagesWritten(Id),
    Published,
}

/// A step of a checkpoint, in the order [`Database::checkpoint_steps`] gives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CheckpointStep {
    /// Wait until the journal is durable through the commit noted.
    WaitForJournal,
    /// Sync the data file.
    SyncData,
    /// Write the other meta.
    WriteMeta,
    /// Sync the meta.
    SyncMeta,
    /// Publish the checkpoint's sequence number.
    Publish,
    /// Delete the journal up to the commit noted.
    Trim,
}

/// A step of recovery, in the order [`Database::recovery_steps`] gives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RecoveryStep {
    /// Sync the journal and the data file as they are.
    SyncFirst,
    /// Take the newest meta that verifies, check the journal continues from it, and replay the tail.
    Replay,
    /// Sync the journal.
    SyncJournal,
    /// Sync the data file.
    SyncData,
    /// Write the other meta, with the new epoch.
    WriteMeta,
    /// Sync the meta.
    SyncMeta,
    /// Publish the recovered state and let processes in.
    Open,
}

/// Where recovery is.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Recovering {
    /// Steps done.
    done: u8,
    /// The meta's commit, the commit replay reached, the epoch chosen, and the meta to write.
    from: Id,
    reached: Id,
    epoch: u8,
    slot: u8,
    /// Replay stopped at a large commit's record.
    at_barrier: bool,
}

/// What a meta being written is on disk after the power goes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Tear {
    /// What was there before.
    Old,
    /// What was being written.
    New,
    /// Neither: its checksum fails.
    Torn,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A writer takes the writer lock and sets the in-progress word (commit step 1).
    Begin {
        /// Whether the commit is a large one.
        barrier: bool,
    },
    /// Part of the commit's record reaches the journal.
    AppendStart,
    /// The rest of it does (commit step 2).
    AppendFinish,
    /// The dirty pages are written into the data file (commit step 3).
    WritePages,
    /// The roots and the committed sequence number are published (commit step 4).
    Publish,
    /// The in-progress word is cleared and the lock released (commit step 4).
    ClearWord,
    /// The next writer does one thing toward mending what a dead writer left.
    Mend,
    /// A process notes the committed sequence number and starts a sync of the journal.
    SyncBegin,
    /// The sync returns, and the durable sequence number is published.
    SyncEnd,
    /// A checkpointer notes the committed sequence number and its roots (checkpoint step 1).
    Note,
    /// The checkpointer's next step.
    Checkpoint(CheckpointStep),
    /// A reader releases what it read at the committed snapshot.
    Release,
    /// The writer dies; other processes live.
    WriterDies,
    /// The checkpointer dies; other processes live.
    CheckpointerDies,
    /// Every process dies and the machine stays up.
    AllDie,
    /// The power goes.
    PowerLoss {
        /// The journal positions not yet synced that reach the disk, as a bit each.
        journal: u8,
        /// What each meta is on disk.
        metas: [Tear; 2],
    },
    /// Recovery's next step.
    Recover(RecoveryStep),
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    // What is known of the run and is no part of the system.
    commits: Vec<Born>,
    acknowledged: Id,
    released: Id,
    /// The newest commit published since the power last went.
    seen: Id,
    refused: bool,
    corrupt: bool,
    spent: Spent,
    // The journal: the commit its first position follows, and each position in the cache and on disk.
    base: Id,
    cache: Vec<Slot>,
    disk: Vec<Slot>,
    // The data file.
    pages: Id,
    pages_disk: Id,
    metas: [Option<Meta>; 2],
    metas_disk: [Option<Meta>; 2],
    lock: Lock,
    writer: Writer,
    /// The commit a running sync noted.
    syncer: Option<Id>,
    /// The commit a running checkpoint noted, and how many steps it has done.
    checkpointer: Option<(Id, u8)>,
    /// `None` while the database is open.
    recovery: Option<Recovering>,
}

impl State {
    fn born(&self, id: Id) -> Born {
        match id {
            0 => Born { seq: Seq { epoch: 0, number: 0 }, prev: 0, barrier: false },
            id => self.commits[usize::from(id) - 1],
        }
    }

    /// Whether `a` is `b` or is in `b`'s history.
    fn within(&self, a: Id, mut b: Id) -> bool {
        loop {
            if a == b {
                return true;
            }
            if b == 0 {
                return false;
            }
            b = self.born(b).prev;
        }
    }

    fn position(&self, id: Id) -> Option<usize> {
        self.cache.iter().position(|slot| *slot == Slot::Record(id))
    }

    /// The journal positions whose content in the cache is not what the disk has.
    fn unsynced(&self) -> Vec<usize> {
        (0..self.cache.len()).filter(|&at| self.disk.get(at) != Some(&self.cache[at])).collect()
    }

    /// Put `positions` of the cache on disk. A position the disk never had, short of one written, is torn.
    fn sync_journal(&mut self, positions: impl Iterator<Item = usize>) {
        for at in positions {
            if self.disk.len() <= at {
                self.disk.resize(at + 1, Slot::Torn);
            }
            self.disk[at] = self.cache[at];
        }
    }

    /// Delete the journal through `id`'s record.
    fn trim(&mut self, id: Id) {
        if let Some(at) = self.position(id) {
            self.cache.drain(..=at);
            self.disk.drain(..self.disk.len().min(at + 1));
            self.base = id;
        }
    }

    /// The newer of the two metas as the cache has them, and its slot.
    fn newest_meta(&self) -> Option<(usize, Meta)> {
        let key = |meta: &Meta| (meta.epoch, self.born(meta.at).seq);
        let found = self.metas.iter().enumerate().filter_map(|(slot, meta)| meta.map(|meta| (slot, meta)));
        found.max_by_key(|(_, meta)| key(meta))
    }

    /// Raise what is acknowledged durable to what the published numbers now allow.
    fn acknowledge(&mut self, protocol: &Protocol) {
        let (durable, checkpoint) = (self.lock.journal_durable, self.lock.checkpoint);
        // The commits the journal is durable through that the checkpoint does not hold, oldest first.
        let mut after = Vec::new();
        let mut at = durable;
        while at != 0 && !self.within(at, checkpoint) {
            after.push(at);
            at = self.born(at).prev;
        }
        let mut allowed = if after.is_empty() { durable } else { at };
        for &id in after.iter().rev() {
            if protocol.barriers_hold_acknowledgement && self.born(id).barrier {
                break;
            }
            allowed = id;
        }
        if self.within(self.acknowledged, allowed) {
            self.acknowledged = allowed;
        }
    }

    /// The record a dead writer appended and did not publish, if the journal ends in one.
    fn orphan(&self) -> Option<Id> {
        match self.cache.last() {
            Some(&Slot::Record(id)) if id != self.lock.committed && self.born(id).prev == self.lock.committed => {
                Some(id)
            }
            _ => None,
        }
    }
}

impl Database {
    /// The steps of a checkpoint after it has noted its commit, in order.
    pub fn checkpoint_steps(&self) -> Vec<CheckpointStep> {
        use CheckpointStep::{Publish, SyncData, SyncMeta, Trim, WaitForJournal, WriteMeta};
        let protocol = &self.protocol;
        let mut steps = Vec::new();
        if protocol.checkpoint_waits_for_journal {
            steps.push(WaitForJournal);
        }
        if protocol.data_synced_before_meta {
            steps.push(SyncData);
        }
        steps.push(WriteMeta);
        if !protocol.trim_after_meta_synced {
            steps.push(Trim);
        }
        steps.push(SyncMeta);
        if !protocol.data_synced_before_meta {
            steps.push(SyncData);
        }
        steps.push(Publish);
        if protocol.trim_after_meta_synced {
            steps.push(Trim);
        }
        steps
    }

    /// The steps of recovery, in order.
    pub fn recovery_steps(&self) -> Vec<RecoveryStep> {
        use RecoveryStep::{Open, Replay, SyncData, SyncFirst, SyncJournal, SyncMeta, WriteMeta};
        let protocol = &self.protocol;
        let mut steps = Vec::new();
        if protocol.recovery_syncs_first {
            steps.push(SyncFirst);
        }
        steps.push(Replay);
        if protocol.checkpoint_waits_for_journal {
            steps.push(SyncJournal);
        }
        steps.extend([SyncData, WriteMeta]);
        if protocol.recovery_checkpoint_synced_before_open {
            steps.push(SyncMeta);
        }
        steps.push(Open);
        steps
    }

    fn checkpoint(&self, state: &mut State, noted: Id, step: CheckpointStep) {
        let slot = usize::from(1 - state.lock.slot);
        match step {
            CheckpointStep::WaitForJournal => {}
            CheckpointStep::SyncData => state.pages_disk = state.pages,
            CheckpointStep::WriteMeta => state.metas[slot] = Some(Meta { at: noted, epoch: state.lock.epoch }),
            CheckpointStep::SyncMeta => state.metas_disk[slot] = state.metas[slot],
            CheckpointStep::Publish => {
                state.lock.checkpoint = noted;
                state.lock.slot = 1 - state.lock.slot;
                state.acknowledge(&self.protocol);
            }
            CheckpointStep::Trim => state.trim(noted),
        }
    }

    fn recover(&self, state: &mut State, mut at: Recovering, step: RecoveryStep) {
        match step {
            RecoveryStep::SyncFirst => {
                state.sync_journal(0..state.cache.len());
                state.metas_disk = state.metas;
                state.pages_disk = state.pages;
            }
            RecoveryStep::Replay => {
                // 1. The newest meta whose checksum verifies. 2. Its pages verify. 3. The journal continues from it.
                let Some((slot, meta)) = state.newest_meta() else {
                    state.refused = true;
                    return;
                };
                let start = if meta.at == state.base { Some(0) } else { state.position(meta.at).map(|at| at + 1) };
                let (true, Some(start)) = (state.within(meta.at, state.pages), start) else {
                    state.refused = true;
                    return;
                };
                // 4. Replay the tail in order, stopping at the first broken link or at a barrier.
                let (mut reached, mut end) = (meta.at, start);
                for position in start..state.cache.len() {
                    let Slot::Record(id) = state.cache[position] else { break };
                    let born = state.born(id);
                    if born.prev != reached {
                        break;
                    }
                    if born.barrier {
                        if self.protocol.replay_stops_at_barrier {
                            at.at_barrier = true;
                            break;
                        }
                        // Its record has no operations: what replay makes of it is not that commit.
                        state.corrupt = true;
                    }
                    (reached, end) = (id, position + 1);
                }
                state.cache.truncate(end);
                state.pages = reached;
                // 5. A new epoch.
                let epoch = if self.protocol.epochs { meta.epoch + 1 } else { meta.epoch };
                at = Recovering { from: meta.at, reached, epoch, slot: 1 - slot as u8, ..at };
            }
            RecoveryStep::SyncJournal => state.sync_journal(0..state.cache.len()),
            RecoveryStep::SyncData => state.pages_disk = state.pages,
            RecoveryStep::WriteMeta => {
                state.metas[usize::from(at.slot)] = Some(Meta { at: at.reached, epoch: at.epoch });
            }
            RecoveryStep::SyncMeta => state.metas_disk[usize::from(at.slot)] = state.metas[usize::from(at.slot)],
            RecoveryStep::Open => {
                let reached = at.reached;
                state.lock = Lock {
                    in_progress: false,
                    committed: reached,
                    journal_durable: reached,
                    checkpoint: reached,
                    slot: at.slot,
                    epoch: at.epoch,
                };
                // Everything replayed is in the checkpoint: the journal starts again after it.
                let replayed = state.cache.len();
                state.cache.clear();
                state.disk.drain(..state.disk.len().min(replayed));
                state.base = reached;
                state.seen = reached;
                state.acknowledge(&self.protocol);
                state.recovery = None;
                return;
            }
        }
        state.recovery = Some(Recovering { done: at.done + 1, ..at });
    }

    fn mend(&self, state: &mut State) {
        if state.cache.last() == Some(&Slot::Torn) && self.protocol.torn_tail_discarded {
            state.cache.pop();
        } else if let Some(orphan) = state.orphan() {
            // A complete record is a commit: write its pages, then publish it.
            if state.pages != orphan {
                state.pages = orphan;
            } else {
                state.lock.committed = orphan;
                state.seen = orphan;
            }
        } else {
            state.lock.in_progress = false;
        }
    }

    fn power_loss(&self, state: &mut State, journal: u8, metas: [Tear; 2]) {
        let unsynced = state.unsynced();
        let survive = unsynced.iter().enumerate().filter(|(bit, _)| journal & (1 << bit) != 0).map(|(_, at)| *at);
        state.sync_journal(survive.collect::<Vec<_>>().into_iter());
        for (slot, tear) in metas.into_iter().enumerate() {
            match tear {
                Tear::Old => {}
                Tear::New => state.metas_disk[slot] = state.metas[slot],
                Tear::Torn => state.metas_disk[slot] = None,
            }
        }
        // The page cache is gone: what is read from now on is what is on disk.
        state.cache = state.disk.clone();
        state.metas = state.metas_disk;
        state.pages = state.pages_disk;
        state.seen = 0;
        self.close(state);
    }

    /// No process is left: the lock file is not read again until recovery has rewritten it.
    fn close(&self, state: &mut State) {
        state.lock = Lock::default();
        state.writer = Writer::Idle;
        state.syncer = None;
        state.checkpointer = None;
        state.recovery = Some(Recovering { done: 0, from: 0, reached: 0, epoch: 0, slot: 0, at_barrier: false });
    }
}

impl Model for Database {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let genesis = Some(Meta { at: 0, epoch: 0 });
        vec![State {
            commits: Vec::new(),
            acknowledged: 0,
            released: 0,
            seen: 0,
            refused: false,
            corrupt: false,
            spent: Spent::default(),
            base: 0,
            cache: Vec::new(),
            disk: Vec::new(),
            pages: 0,
            pages_disk: 0,
            metas: [genesis; 2],
            metas_disk: [genesis; 2],
            lock: Lock::default(),
            writer: Writer::Idle,
            syncer: None,
            checkpointer: None,
            recovery: None,
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        if state.refused {
            return actions;
        }
        let (bounds, spent, lock) = (&self.bounds, &state.spent, &state.lock);

        if spent.power_losses < bounds.power_losses {
            let unsynced = state.unsynced().len();
            let dirty = [0, 1].map(|slot| state.metas[slot] != state.metas_disk[slot]);
            let fresh = state.recovery.is_some_and(|at| at.done == 0);
            // A power loss with nothing unsynced, straight after one, changes nothing.
            if !fresh || unsynced > 0 || dirty.contains(&true) || state.pages != state.pages_disk {
                let tears = |dirty: bool| if dirty { vec![Tear::Old, Tear::New, Tear::Torn] } else { vec![Tear::Old] };
                for journal in 0..(1u8 << unsynced) {
                    for first in tears(dirty[0]) {
                        for second in tears(dirty[1]) {
                            actions.push(Action::PowerLoss { journal, metas: [first, second] });
                        }
                    }
                }
            }
        }
        if spent.die_alls < bounds.die_alls && state.recovery.is_none_or(|at| at.done > 0) {
            actions.push(Action::AllDie);
        }

        if let Some(at) = state.recovery {
            // Recovery holds the recovery lock: nothing else runs until it opens.
            actions.push(Action::Recover(self.recovery_steps()[usize::from(at.done)]));
            return actions;
        }

        match state.writer {
            Writer::Idle if lock.in_progress => actions.push(Action::Mend),
            Writer::Idle if spent.commits < bounds.commits => {
                actions.push(Action::Begin { barrier: false });
                if spent.barriers < bounds.barriers {
                    actions.push(Action::Begin { barrier: true });
                }
            }
            Writer::Idle => {}
            Writer::Begun { .. } => actions.push(Action::AppendStart),
            Writer::Appending { .. } => actions.push(Action::AppendFinish),
            Writer::Appended(_) => actions.push(Action::WritePages),
            Writer::PagesWritten(_) => actions.push(Action::Publish),
            Writer::Published => actions.push(Action::ClearWord),
        }
        match state.syncer {
            None if lock.committed != lock.journal_durable => actions.push(Action::SyncBegin),
            None => {}
            Some(_) => actions.push(Action::SyncEnd),
        }
        match state.checkpointer {
            None if lock.committed != lock.checkpoint && spent.checkpoints < bounds.checkpoints => {
                actions.push(Action::Note);
            }
            None => {}
            Some((noted, done)) => {
                let step = self.checkpoint_steps()[usize::from(done)];
                if step != CheckpointStep::WaitForJournal || state.within(noted, lock.journal_durable) {
                    actions.push(Action::Checkpoint(step));
                }
            }
        }
        let gate = !self.protocol.output_gate || state.within(lock.committed, state.acknowledged);
        if lock.committed != state.released && state.within(state.released, lock.committed) && gate {
            actions.push(Action::Release);
        }
        if spent.deaths < bounds.deaths {
            if state.writer != Writer::Idle {
                actions.push(Action::WriterDies);
            }
            if state.checkpointer.is_some() {
                actions.push(Action::CheckpointerDies);
            }
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        match *action {
            Action::Begin { barrier } => {
                state.spent.commits += 1;
                state.spent.barriers += u8::from(barrier);
                state.lock.in_progress = self.protocol.in_progress_word;
                state.writer = Writer::Begun { barrier };
            }
            Action::AppendStart => {
                let Writer::Begun { barrier } = state.writer else { unreachable!("{action:?} in {state:?}") };
                state.cache.push(Slot::Torn);
                state.writer = Writer::Appending { barrier };
            }
            Action::AppendFinish => {
                let Writer::Appending { barrier } = state.writer else { unreachable!("{action:?} in {state:?}") };
                let prev = state.lock.committed;
                let seq = Seq { epoch: state.lock.epoch, number: state.born(prev).seq.number + 1 };
                state.commits.push(Born { seq, prev, barrier });
                let id = state.commits.len() as Id;
                *state.cache.last_mut().expect("the record was begun") = Slot::Record(id);
                state.writer = Writer::Appended(id);
            }
            Action::WritePages => {
                let Writer::Appended(id) = state.writer else { unreachable!("{action:?} in {state:?}") };
                state.pages = id;
                state.writer = Writer::PagesWritten(id);
            }
            Action::Publish => {
                let Writer::PagesWritten(id) = state.writer else { unreachable!("{action:?} in {state:?}") };
                state.lock.committed = id;
                state.seen = id;
                state.writer = Writer::Published;
            }
            Action::ClearWord => {
                state.lock.in_progress = false;
                state.writer = Writer::Idle;
            }
            Action::Mend => self.mend(&mut state),
            Action::SyncBegin => state.syncer = Some(state.lock.committed),
            Action::SyncEnd => {
                let noted = state.syncer.take().expect("a sync is running");
                // Everything written before the sync began is on disk. What was appended since may be or not.
                if let Some(at) = state.position(noted) {
                    state.sync_journal(0..=at);
                }
                let publish = if self.protocol.sync_publishes_what_it_noted { noted } else { state.lock.committed };
                if state.within(state.lock.journal_durable, publish) {
                    state.lock.journal_durable = publish;
                }
                state.acknowledge(&self.protocol);
            }
            Action::Note => {
                state.spent.checkpoints += 1;
                state.checkpointer = Some((state.lock.committed, 0));
            }
            Action::Checkpoint(step) => {
                let (noted, done) = state.checkpointer.expect("a checkpoint is running");
                self.checkpoint(&mut state, noted, step);
                let last = usize::from(done) + 1 == self.checkpoint_steps().len();
                state.checkpointer = if last { None } else { Some((noted, done + 1)) };
            }
            Action::Release => state.released = state.lock.committed,
            Action::WriterDies => {
                state.spent.deaths += 1;
                state.writer = Writer::Idle;
            }
            Action::CheckpointerDies => {
                state.spent.deaths += 1;
                state.checkpointer = None;
            }
            Action::AllDie => {
                state.spent.die_alls += 1;
                self.close(&mut state);
            }
            Action::PowerLoss { journal, metas } => {
                state.spent.power_losses += 1;
                self.power_loss(&mut state, journal, metas);
            }
            Action::Recover(step) => {
                let at = state.recovery.expect("recovery is running");
                self.recover(&mut state, at, step);
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Action, RecoveryStep, Slot, State, Writer};

    /// The database is open, with no process mid-step: the only states that may have nothing left to do.
    pub fn at_rest(state: &State) -> bool {
        state.recovery.is_none()
            && state.writer == Writer::Idle
            && !state.lock.in_progress
            && state.syncer.is_none()
            && state.checkpointer.is_none()
    }

    /// Recovery never refuses the files a crash left.
    pub fn every_crash_opens(state: &State) -> bool {
        !state.refused
    }

    /// What recovery opens is a history of commits that happened, in the order they happened.
    pub fn what_opens_is_a_committed_prefix(state: &State) -> bool {
        !state.corrupt
    }

    /// No two commits were ever given the same sequence number.
    pub fn no_sequence_number_is_issued_twice(state: &State) -> bool {
        let seqs = &state.commits;
        seqs.iter().enumerate().all(|(at, born)| seqs[..at].iter().all(|earlier| earlier.seq != born.seq))
    }

    /// Every commit acknowledged durable has its record on disk, or is held by the checkpoint.
    pub fn what_is_acknowledged_is_on_disk(state: &State) -> bool {
        if state.recovery.is_some() {
            return true;
        }
        let mut id = state.acknowledged;
        while !state.within(id, state.base) {
            if state.position(id).is_none_or(|at| state.disk.get(at) != Some(&Slot::Record(id))) {
                return false;
            }
            id = state.born(id).prev;
        }
        true
    }

    fn opens_holding(action: &Action, after: &State, commit: u8) -> bool {
        *action != Action::Recover(RecoveryStep::Open) || after.within(commit, after.lock.committed)
    }

    /// What recovery opens holds every commit acknowledged durable.
    pub fn no_acknowledged_commit_is_lost(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.acknowledged)
    }

    /// What recovery opens holds everything a reader released.
    pub fn nothing_released_is_lost(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.released)
    }

    /// With the power still on, what recovery opens holds every commit a reader could have seen.
    pub fn only_a_power_loss_loses_a_commit(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.seen)
    }

    /// While a process lives, the published commit only moves forward.
    pub fn a_published_commit_is_not_taken_back(before: &State, _: &Action, after: &State) -> bool {
        before.recovery.is_some()
            || after.recovery.is_some()
            || after.within(before.lock.committed, after.lock.committed)
    }

    /// A writer died at each step of a commit, each left for the next writer to find.
    pub mod a_writer_died {
        use super::super::{Slot, State, Writer};

        fn left(state: &State) -> bool {
            state.recovery.is_none() && state.writer == Writer::Idle && state.lock.in_progress
        }

        /// After setting the word, before any of its record.
        pub fn before_its_record(state: &State) -> bool {
            left(state) && state.orphan().is_none() && state.cache.last() != Some(&Slot::Torn) && {
                // The journal ends at the published commit.
                state.cache.last().is_none_or(|slot| *slot == Slot::Record(state.lock.committed))
            }
        }

        /// With part of its record written.
        pub fn mid_record(state: &State) -> bool {
            left(state) && state.cache.last() == Some(&Slot::Torn)
        }

        /// With its record whole and its pages not written.
        pub fn before_its_pages(state: &State) -> bool {
            left(state) && state.orphan().is_some_and(|id| state.pages != id)
        }

        /// With its pages written and nothing published.
        pub fn before_publishing(state: &State) -> bool {
            left(state) && state.orphan().is_some_and(|id| state.pages == id)
        }

        /// Published, with the word still set.
        pub fn before_clearing_the_word(state: &State) -> bool {
            left(state) && state.lock.committed != 0 && state.cache.last() == Some(&Slot::Record(state.lock.committed))
        }
    }

    /// Recovery started from a checkpoint that was not the empty database and replayed at least one record.
    pub fn recovery_replays_after_a_checkpoint(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.done > 0 && at.from != 0 && at.reached != at.from)
    }

    /// Recovery stopped at a large commit's record.
    pub fn replay_stops_at_a_barrier(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.at_barrier)
    }

    /// A commit that was published is gone after a power loss, and the database is open again.
    pub fn a_power_loss_loses_a_commit(state: &State) -> bool {
        state.recovery.is_none()
            && state.spent.power_losses > 0
            && (1..=state.commits.len() as u8).any(|id| !state.within(id, state.lock.committed))
            && state.commits.len() as u8 > state.born(state.lock.committed).seq.number
    }

    /// A commit is acknowledged durable that is a large commit or comes after one.
    pub fn a_barrier_is_acknowledged(state: &State) -> bool {
        let mut id = state.acknowledged;
        while id != 0 {
            if state.born(id).barrier {
                return true;
            }
            id = state.born(id).prev;
        }
        false
    }

    /// The disk holds a record past the journal's end: one recovery discarded, which the next power loss brings
    /// back.
    pub fn a_discarded_record_is_still_on_disk(state: &State) -> bool {
        state.recovery.is_none() && state.disk.len() > state.cache.len()
    }

    /// Recovery was itself cut short and ran again.
    pub fn recovery_is_cut_short(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.done == 0) && state.spent.power_losses + state.spent.die_alls >= 2
    }

    /// A commit made after a recovery: its sequence number is of a later epoch.
    pub fn a_commit_follows_a_recovery(state: &State) -> bool {
        state.commits.iter().any(|born| born.seq.epoch > 0)
    }

    /// A reader released a commit.
    pub fn a_reader_releases(state: &State) -> bool {
        state.released != 0
    }
}

#[cfg(test)]
mod tests {
    use super::holds::{self, a_writer_died};
    use super::{Bounds, Database, Protocol, State};
    use crate::explore::{Check, Finding, Report};

    const NONE: Bounds = Bounds { commits: 0, barriers: 0, checkpoints: 0, deaths: 0, die_alls: 0, power_losses: 0 };

    /// Everything the three claims say, of one database.
    fn check(database: &Database) -> Check<'_, Database> {
        Check::new(database)
            .may_end(holds::at_rest)
            .always("every crash opens", holds::every_crash_opens)
            .always("what opens is a committed prefix", holds::what_opens_is_a_committed_prefix)
            .always("no sequence number is issued twice", holds::no_sequence_number_is_issued_twice)
            .always("what is acknowledged durable is on disk", holds::what_is_acknowledged_is_on_disk)
            .step("no acknowledged commit is lost", holds::no_acknowledged_commit_is_lost)
            .step("nothing released is lost", holds::nothing_released_is_lost)
            .step("only a power loss loses a commit", holds::only_a_power_loss_loses_a_commit)
            .step("a published commit is not taken back", holds::a_published_commit_is_not_taken_back)
            .limit(8_000_000)
    }

    fn design(bounds: Bounds) -> Database {
        Database { protocol: Protocol::DESIGN, bounds }
    }

    /// The run held, and how much it visited is said where `--nocapture` shows it.
    fn held(name: &str, report: Report<Database>) {
        report.assert_holds();
        eprintln!("commit: {name}: {} states, depth {}", report.states, report.depth);
    }

    /// One property alone, so that a run without a rule says which claim that rule holds up.
    fn always(database: &Database, property: &'static str, holds: fn(&State) -> bool) -> String {
        broken(Check::new(database).may_end(rests_or_refuses).always(property, holds).limit(8_000_000).run())
    }

    fn step(database: &Database, property: &'static str, holds: fn(&State, &super::Action, &State) -> bool) -> String {
        broken(Check::new(database).may_end(rests_or_refuses).step(property, holds).limit(8_000_000).run())
    }

    fn rests_or_refuses(state: &State) -> bool {
        holds::at_rest(state) || !holds::every_crash_opens(state)
    }

    /// The property a run broke with the trace to it, or what else the run found.
    fn broken(report: Report<Database>) -> String {
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("commit: broken: {property}, in {} steps", trace.steps.len());
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    // holds: sequence.never-reissued
    #[test]
    fn a_process_dying_at_any_step_loses_nothing() {
        let database = design(Bounds { commits: 4, checkpoints: 2, deaths: 2, die_alls: 1, ..NONE });
        let report = check(&database)
            .sometimes("a writer died before its record", a_writer_died::before_its_record)
            .sometimes("a writer died mid-record", a_writer_died::mid_record)
            .sometimes("a writer died before its pages", a_writer_died::before_its_pages)
            .sometimes("a writer died before publishing", a_writer_died::before_publishing)
            .sometimes("a writer died before clearing the word", a_writer_died::before_clearing_the_word)
            .sometimes("recovery replays after a checkpoint", holds::recovery_replays_after_a_checkpoint)
            .sometimes("a reader releases", holds::a_reader_releases)
            .run();
        held("deaths", report);
    }

    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    // holds: sequence.never-reissued
    #[test]
    fn a_power_loss_at_any_step_opens_to_a_durable_prefix() {
        let database = design(Bounds { commits: 4, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE });
        let report = check(&database)
            .sometimes("recovery replays after a checkpoint", holds::recovery_replays_after_a_checkpoint)
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .sometimes("a writer died mid-record", a_writer_died::mid_record)
            .sometimes("a reader releases", holds::a_reader_releases)
            .run();
        held("one power loss", report);
    }

    // holds: commit.durable-prefix
    // holds: sequence.never-reissued
    #[test]
    fn a_second_crash_during_or_after_recovery_opens_to_a_durable_prefix() {
        let database = design(Bounds { commits: 3, checkpoints: 2, die_alls: 1, power_losses: 2, ..NONE });
        let report = check(&database)
            .sometimes("recovery is cut short", holds::recovery_is_cut_short)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .run();
        held("two power losses", report);
    }

    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    #[test]
    fn a_large_commit_is_durable_only_under_a_checkpoint() {
        let database = design(Bounds { commits: 3, barriers: 1, checkpoints: 2, deaths: 1, power_losses: 2, ..NONE });
        let report = check(&database)
            .sometimes("replay stops at a barrier", holds::replay_stops_at_a_barrier)
            .sometimes("a barrier is acknowledged", holds::a_barrier_is_acknowledged)
            .sometimes("a discarded record is still on disk", holds::a_discarded_record_is_still_on_disk)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .run();
        held("a large commit", report);
    }

    /// What the design does with a large commit that no checkpoint holds yet: it is published, readers see it, and
    /// replay cannot make it again. If every process then dies it is gone, and so is every commit after it, with
    /// the power on throughout. None of them was acknowledged durable, so no claim is broken; it is here so that
    /// the cost is on the record.
    #[test]
    fn a_large_commit_not_yet_under_a_checkpoint_is_lost_when_every_process_dies() {
        let database = design(Bounds { commits: 2, barriers: 1, die_alls: 1, ..NONE });
        let property = "only a power loss loses a commit";
        assert_eq!(step(&database, property, holds::only_a_power_loss_loses_a_commit), property);
        // With no large commit, nothing a reader saw is lost while the power stays on.
        let report = check(&design(Bounds { commits: 3, checkpoints: 1, deaths: 1, die_alls: 2, ..NONE })).run();
        held("every process dies twice", report);
    }

    fn without(rule: fn(&mut Protocol), bounds: Bounds) -> Database {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Database { protocol, bounds }
    }

    #[test]
    fn without_the_in_progress_word_a_sequence_number_is_issued_twice() {
        let database = without(|rules| rules.in_progress_word = false, Bounds { commits: 2, deaths: 1, ..NONE });
        let property = "no sequence number is issued twice";
        assert_eq!(always(&database, property, holds::no_sequence_number_is_issued_twice), property);
    }

    #[test]
    fn with_a_torn_record_left_in_the_journal_a_commit_is_lost_with_the_power_on() {
        let bounds = Bounds { commits: 2, deaths: 1, die_alls: 1, ..NONE };
        let database = without(|rules| rules.torn_tail_discarded = false, bounds);
        let property = "only a power loss loses a commit";
        assert_eq!(step(&database, property, holds::only_a_power_loss_loses_a_commit), property);
    }

    #[test]
    fn a_sync_that_publishes_what_it_finds_acknowledges_a_record_not_on_disk() {
        let database = without(|rules| rules.sync_publishes_what_it_noted = false, Bounds { commits: 2, ..NONE });
        let property = "what is acknowledged durable is on disk";
        assert_eq!(always(&database, property, holds::what_is_acknowledged_is_on_disk), property);
    }

    #[test]
    fn a_checkpoint_ahead_of_the_durable_journal_is_refused_after_a_power_loss() {
        let bounds = Bounds { commits: 1, checkpoints: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.checkpoint_waits_for_journal = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn a_meta_written_before_its_pages_are_synced_is_refused_after_a_power_loss() {
        let bounds = Bounds { commits: 1, checkpoints: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.data_synced_before_meta = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn a_journal_trimmed_before_its_meta_is_synced_is_refused_after_a_power_loss() {
        let bounds = Bounds { commits: 1, checkpoints: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.trim_after_meta_synced = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn a_large_commit_acknowledged_on_its_record_alone_is_lost() {
        let bounds = Bounds { commits: 1, barriers: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.barriers_hold_acknowledgement = false, bounds);
        let property = "no acknowledged commit is lost";
        assert_eq!(step(&database, property, holds::no_acknowledged_commit_is_lost), property);
    }

    #[test]
    fn replay_that_passes_a_large_commit_opens_what_was_never_committed() {
        let bounds = Bounds { commits: 1, barriers: 1, die_alls: 1, ..NONE };
        let database = without(|rules| rules.replay_stops_at_barrier = false, bounds);
        let property = "what opens is a committed prefix";
        assert_eq!(always(&database, property, holds::what_opens_is_a_committed_prefix), property);
    }

    #[test]
    fn without_epochs_a_sequence_number_lost_to_a_power_loss_is_issued_again() {
        let database = without(|rules| rules.epochs = false, Bounds { commits: 2, power_losses: 1, ..NONE });
        let property = "no sequence number is issued twice";
        assert_eq!(always(&database, property, holds::no_sequence_number_is_issued_twice), property);
    }

    #[test]
    fn a_recovery_checkpoint_not_synced_before_the_open_is_refused_after_the_next_power_loss() {
        let bounds = Bounds { commits: 1, power_losses: 2, ..NONE };
        let database = without(|rules| rules.recovery_checkpoint_synced_before_open = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn recovery_that_trusts_the_page_cache_can_overwrite_the_only_durable_meta() {
        let bounds = Bounds { commits: 2, checkpoints: 2, die_alls: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.recovery_syncs_first = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn without_the_output_gate_what_a_reader_released_is_lost() {
        let database = without(|rules| rules.output_gate = false, Bounds { commits: 1, power_losses: 1, ..NONE });
        let property = "nothing released is lost";
        assert_eq!(step(&database, property, holds::nothing_released_is_lost), property);
    }
}
