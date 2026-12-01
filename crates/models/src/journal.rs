//! Commit, durability, checkpoint and recovery, with a process dying or the power going at every step.
//!
//! The model follows `docs/design.md`, Commit, durability and recovery, step for step. The journal is the only
//! root: a commit, a checkpoint and the start of a session are all records in it, and the data file holds pages and
//! nothing that says where the database is. What the model keeps of the system:
//!
//! - **The journal**, segment by segment and position by position, as it is in the page cache and as it is on
//!   disk. A sync moves positions from the first to the second. A power loss keeps any subset of the positions not
//!   yet synced, and loses a segment whose creation was not synced, whatever was synced into it.
//! - **The data file**: for each commit, whether all its pages are there, in the cache and on disk. A power loss
//!   keeps any subset of the commits whose pages were not yet synced.
//! - **The lock file**: the in-progress word, the committed, durable and checkpoint sequence numbers, the session's
//!   epoch. It survives a death and not a power loss, and recovery never reads it.
//! - **The processes**: one writer at a time (the writer lock), a syncer, one or two checkpointers, readers that
//!   release output, and recovery.
//!
//! What it leaves out: what a commit holds (a commit is its place in a history), page reuse (`reclaim.rs`), staged
//! values (`staging.rs`), a record that spans segments, a failed write, a sync of the journal that lies, and damage
//! to the medium. A sync of the data file that lies is in: it is the fault the previous checkpoint is kept for.
//!
//! [`Protocol`] is the design, one field per rule; a rule set to `false` is the design without it, which is how a
//! test shows the rule is needed.

use crate::explore::Model;

/// A commit, numbered as it was appended: 0 is the empty database. An id is never used twice, so it names one
/// commit across every crash, which a sequence number is only claimed to.
pub type Id = u8;

/// A sequence number: the session it was issued in, and the commit's place in its history.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Seq {
    /// The session, counted from the first: each starts with a record of its own.
    pub epoch: u8,
    /// One more than the commit before it.
    pub number: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Born {
    seq: Seq,
    /// The commit its record is chained to.
    prev: Id,
}

/// One position of the journal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Commit(Id),
    /// The data file, synced, holds the tree as of this commit.
    Checkpoint(Id),
    /// A session starts: the sequence numbers issued after it carry this epoch.
    Epoch(u8),
    /// The journal goes on in the next segment. Whatever this segment holds after it is not read.
    Seal,
    /// Part of a record, or nothing that verifies.
    Torn,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Segment {
    /// Whether its creation is on disk. One that is not is gone after a power loss, whatever was synced into it.
    on_disk: bool,
    cache: Vec<Slot>,
    disk: Vec<Slot>,
}

/// The design, one field per rule. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// The writer sets the in-progress word, and the next writer mends what a dead one left.
    pub in_progress_word: bool,
    /// The next writer discards a torn record at the journal's tail before it appends.
    pub torn_tail_discarded: bool,
    /// A sync publishes as durable the committed sequence number it noted before it began, not the one it finds
    /// when it returns.
    pub sync_publishes_what_it_noted: bool,
    /// A reader releases what it read only once the commit it read is acknowledged durable.
    pub output_gate: bool,
    /// A checkpoint syncs the data file before it appends its record.
    pub data_synced_before_checkpoint_record: bool,
    /// The journal is trimmed, and pages are reused, up to the checkpoint before the newest, not up to the newest.
    pub trimmed_to_previous_checkpoint: bool,
    /// A session's first record is an epoch record, one more than any the journal holds.
    pub epoch_per_session: bool,
    /// That record is synced before the session's first commit begins.
    pub epoch_synced_before_first_commit: bool,
    /// The journal moves into a new segment only once the segment's creation is synced.
    pub segment_durable_before_use: bool,
    /// The journal leaves a segment by a seal record, and is read into the next segment only through one.
    pub segment_sealed_before_roll: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        in_progress_word: true,
        torn_tail_discarded: true,
        sync_publishes_what_it_noted: true,
        output_gate: true,
        data_synced_before_checkpoint_record: true,
        trimmed_to_previous_checkpoint: true,
        epoch_per_session: true,
        epoch_synced_before_first_commit: true,
        segment_durable_before_use: true,
        segment_sealed_before_roll: true,
    };
}

/// How much may happen in one run: what keeps the model small enough to visit all of.
#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    /// Commits begun.
    pub commits: u8,
    /// Checkpoints begun.
    pub checkpoints: u8,
    /// Deaths of the writer or a checkpointer while other processes live.
    pub deaths: u8,
    /// Times every process dies with the machine still up.
    pub die_alls: u8,
    /// Power losses.
    pub power_losses: u8,
    /// Syncs of the data file that return without having put anything on disk.
    pub lying_syncs: u8,
    /// Journal segments made beyond the first.
    pub segments: u8,
}

/// The database under one protocol and one set of bounds.
#[derive(Clone, Copy, Debug)]
pub struct Database {
    /// The rules in force.
    pub protocol: Protocol,
    /// How much may happen.
    pub bounds: Bounds,
    /// How many processes may checkpoint at once: one or two.
    pub checkpointers: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Spent {
    commits: u8,
    checkpoints: u8,
    deaths: u8,
    die_alls: u8,
    power_losses: u8,
    lying_syncs: u8,
    segments: u8,
}

/// The lock file's shared memory.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Lock {
    in_progress: bool,
    /// The commit whose roots are published.
    committed: Id,
    /// The commit the journal is published as synced through.
    journal_durable: Id,
    /// The newest checkpoint published as durable, and the one before it.
    checkpoint: Id,
    previous: Id,
    /// The session's epoch, once its record is appended, and whether that record is known synced.
    epoch: Option<u8>,
    ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    /// Holds the writer lock; the word is set.
    Begun,
    /// Its pages are in the data file and it has no record yet.
    Paged,
    /// Part of its record is in the journal.
    Appending,
    Recorded(Id),
    Published,
}

/// A step of a checkpoint, in the order [`Database::checkpoint_steps`] gives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CheckpointStep {
    /// Sync the data file.
    SyncData,
    /// Under the writer lock, append the checkpoint's record, unless a checkpoint as new is already published.
    Append,
    /// Sync the journal through that record.
    SyncJournal,
    /// Publish the checkpoint.
    Publish,
    /// Delete the journal up to the checkpoint the rules allow.
    Trim,
}

/// A step of recovery. There are two, and neither syncs.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RecoveryStep {
    /// Read the journal, take the newest checkpoint whose pages verify, and replay what follows it.
    Read,
    /// Publish the recovered state and let processes in.
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Recovering {
    read: bool,
    /// The checkpoint started from, and the commit reached.
    from: Id,
    reached: Id,
    /// What happened on the way, for the checks that it did.
    fell_back: bool,
    replayed: bool,
    crossed_segments: bool,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A process does the next thing toward starting the session: append its epoch record, then sync it.
    Start,
    /// A writer takes the writer lock and sets the in-progress word (commit step 1).
    Begin,
    /// The dirty pages are written into the data file (commit step 2).
    WritePages,
    /// Part of the commit's record reaches the journal.
    AppendStart,
    /// The rest of it does (commit step 3).
    AppendFinish,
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
    /// This checkpointer notes the committed sequence number.
    Note(usize),
    /// Its next step.
    Checkpoint(usize, CheckpointStep),
    /// This checkpointer's sync of the data file returns, and nothing it should have written is on disk.
    DataSyncLies(usize),
    /// A segment is made for the journal to move into.
    MakeSegment,
    /// The segments made so far are synced into their directory.
    SyncSegments,
    /// The journal moves into the next segment.
    Roll,
    /// A reader releases what it read at the committed snapshot.
    Release,
    /// The writer dies; other processes live.
    WriterDies,
    /// This checkpointer dies; other processes live.
    CheckpointerDies(usize),
    /// Every process dies and the machine stays up.
    AllDie,
    /// The power goes.
    PowerLoss {
        /// The unsynced journal positions that reach the disk, a bit each.
        journal: u8,
        /// The commits whose unsynced pages all reach the disk, a bit each.
        pages: u8,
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
    /// The newest checkpoint a writer has reused pages up to: no tree before it is whole.
    reused: Id,
    spent: Spent,
    // The journal: the checkpoint its first record follows, which is also where pages may be reused up to, the
    // newest epoch of the records trimmed away, the segments, and the one being appended to.
    base: Id,
    base_epoch: u8,
    segments: Vec<Segment>,
    tail: usize,
    /// Whether segments are sealed: the rule, here because reading the journal depends on it.
    seals: bool,
    // The data file: the commits whose pages are all there, a bit each, in the cache and on disk.
    pages: u8,
    pages_disk: u8,
    lock: Lock,
    writer: Writer,
    /// The commit a running sync noted.
    syncer: Option<Id>,
    /// For each checkpointer: the commit it noted, and how many steps it has done.
    checkpointers: [Option<(Id, u8)>; 2],
    /// `None` while the database is open.
    recovery: Option<Recovering>,
}

/// What the journal says happened, read from its first record to the first that does not verify.
struct History {
    /// The commits after the base, in order.
    commits: Vec<Id>,
    /// The checkpoints it records, the base first.
    checkpoints: Vec<Id>,
    /// The newest epoch any session started.
    epoch: u8,
    /// Where the next record goes: the segment, and the position in it.
    end: (usize, usize),
    /// Whether commits were read from more than one segment.
    crossed_segments: bool,
}

fn bit(id: Id) -> u8 {
    1 << (id - 1)
}

impl State {
    fn born(&self, id: Id) -> Born {
        match id {
            0 => Born { seq: Seq { epoch: 0, number: 0 }, prev: 0 },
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

    /// Where the newest record of `slot` is in the cache: its segment and position.
    fn find(&self, slot: Slot) -> Option<(usize, usize)> {
        self.segments.iter().enumerate().rev().find_map(|(segment, held)| {
            held.cache.iter().rposition(|at| *at == slot).map(|position| (segment, position))
        })
    }

    /// Read the journal as the cache has it, or as the disk does.
    fn history(&self, on_disk: bool) -> History {
        let mut history = History {
            commits: Vec::new(),
            checkpoints: vec![self.base],
            epoch: self.base_epoch,
            end: (0, 0),
            crossed_segments: false,
        };
        let mut read_from = None;
        for (index, segment) in self.segments.iter().enumerate() {
            if on_disk && !segment.on_disk {
                break;
            }
            let mut goes_on = !self.seals;
            for (position, slot) in (if on_disk { &segment.disk } else { &segment.cache }).iter().enumerate() {
                let last = history.commits.last().copied().unwrap_or(self.base);
                match *slot {
                    Slot::Commit(id) if self.born(id).prev == last => {
                        history.crossed_segments |= read_from.is_some_and(|from| from != index);
                        read_from = Some(index);
                        history.commits.push(id);
                    }
                    // The first broken link, or a torn record: nothing after it is read, in any segment.
                    Slot::Commit(_) | Slot::Torn => {
                        goes_on = false;
                        break;
                    }
                    Slot::Checkpoint(at) if at == self.base || history.commits.contains(&at) => {
                        history.checkpoints.push(at);
                    }
                    // A checkpoint of a commit this history does not hold says nothing about it.
                    Slot::Checkpoint(_) => {}
                    Slot::Epoch(epoch) => history.epoch = history.epoch.max(epoch),
                    Slot::Seal => {
                        goes_on = true;
                        history.end = (index + 1, 0);
                        break;
                    }
                }
                history.end = (index, position + 1);
            }
            if !goes_on {
                break;
            }
        }
        history
    }

    /// The journal positions whose content in the cache is not what the disk has.
    fn unsynced(&self) -> Vec<(usize, usize)> {
        let mut unsynced = Vec::new();
        for (segment, held) in self.segments.iter().enumerate() {
            unsynced.extend(
                (0..held.cache.len()).filter(|&at| held.disk.get(at) != Some(&held.cache[at])).map(|at| (segment, at)),
            );
        }
        unsynced
    }

    fn sync_position(&mut self, (segment, at): (usize, usize)) {
        let held = &mut self.segments[segment];
        if held.disk.len() <= at {
            held.disk.resize(at + 1, Slot::Torn);
        }
        held.disk[at] = held.cache[at];
    }

    /// Put the journal on disk through a position: every earlier segment whole, and that one up to it.
    fn sync_through(&mut self, (segment, position): (usize, usize)) {
        for earlier in 0..segment {
            for at in 0..self.segments[earlier].cache.len() {
                self.sync_position((earlier, at));
            }
        }
        for at in 0..=position {
            self.sync_position((segment, at));
        }
    }

    /// Delete the journal through `id`'s record. Pages may then be reused up to `id`.
    fn trim(&mut self, id: Id) {
        let Some((segment, at)) = self.find(Slot::Commit(id)) else { return };
        let gone = self.segments.drain(..segment).flat_map(|segment| segment.cache).collect::<Vec<_>>();
        let first = &mut self.segments[0];
        let gone = gone.into_iter().chain(first.cache.drain(..=at));
        self.base_epoch = gone.fold(self.base_epoch, |newest, slot| match slot {
            Slot::Epoch(epoch) => newest.max(epoch),
            _ => newest,
        });
        first.disk.drain(..first.disk.len().min(at + 1));
        self.tail -= segment;
        self.base = id;
    }

    /// Raise what is acknowledged durable to what the journal is published as synced through.
    fn acknowledge(&mut self) {
        if self.within(self.acknowledged, self.lock.journal_durable) {
            self.acknowledged = self.lock.journal_durable;
        }
    }

    fn last(&self) -> Option<Slot> {
        self.segments[self.tail].cache.last().copied()
    }

    /// The record a dead writer appended and did not publish, if the journal ends in one.
    fn orphan(&self) -> Option<Id> {
        match self.last() {
            Some(Slot::Commit(id)) if id != self.lock.committed && self.born(id).prev == self.lock.committed => {
                Some(id)
            }
            _ => None,
        }
    }

    /// What the disk holds of the journal and the data file.
    fn on_disk(&self) -> (Vec<(bool, &[Slot])>, u8) {
        (self.segments.iter().map(|segment| (segment.on_disk, segment.disk.as_slice())).collect(), self.pages_disk)
    }
}

impl Database {
    /// The steps of a checkpoint after it has noted its commit, in order.
    pub fn checkpoint_steps(&self) -> Vec<CheckpointStep> {
        use CheckpointStep::{Append, Publish, SyncData, SyncJournal, Trim};
        if self.protocol.data_synced_before_checkpoint_record {
            vec![SyncData, Append, SyncJournal, Publish, Trim]
        } else {
            vec![Append, SyncJournal, Publish, Trim, SyncData]
        }
    }

    /// Do `step` of a checkpoint of `noted`. Whether the checkpoint goes on.
    fn checkpoint(&self, state: &mut State, noted: Id, step: CheckpointStep) -> bool {
        match step {
            CheckpointStep::SyncData => state.pages_disk |= state.pages,
            CheckpointStep::Append => {
                // A checkpoint of this commit or a later one is already published: there is nothing to add.
                if state.within(noted, state.lock.checkpoint) {
                    return false;
                }
                let tail = state.tail;
                state.segments[tail].cache.push(Slot::Checkpoint(noted));
            }
            CheckpointStep::SyncJournal => {
                if let Some(at) = state.find(Slot::Checkpoint(noted)) {
                    state.sync_through(at);
                }
                // Its record follows the commit's, so the sync covers both.
                if state.within(state.lock.journal_durable, noted) {
                    state.lock.journal_durable = noted;
                }
                state.acknowledge();
            }
            CheckpointStep::Publish => {
                if state.within(state.lock.checkpoint, noted) && state.lock.checkpoint != noted {
                    state.lock.previous = state.lock.checkpoint;
                    state.lock.checkpoint = noted;
                }
            }
            CheckpointStep::Trim => {
                let lock = state.lock;
                state.trim(if self.protocol.trimmed_to_previous_checkpoint { lock.previous } else { lock.checkpoint });
            }
        }
        true
    }

    fn recover(&self, state: &mut State, mut at: Recovering, step: RecoveryStep) {
        match step {
            RecoveryStep::Read => {
                let history = state.history(false);
                // A checkpoint's tree verifies if no writer has reused its pages and every commit in its history
                // has its pages in the file.
                let verifies = |state: &State, checkpoint: Id| {
                    let mut whole = state.within(state.reused, checkpoint);
                    let mut commit = checkpoint;
                    while commit != 0 {
                        whole &= state.pages & bit(commit) != 0;
                        commit = state.born(commit).prev;
                    }
                    whole
                };
                let mut checkpoints = history.checkpoints.clone();
                checkpoints.sort_by_key(|checkpoint| std::cmp::Reverse(state.born(*checkpoint).seq.number));
                checkpoints.dedup();
                let Some(from) = checkpoints.iter().copied().find(|checkpoint| verifies(state, *checkpoint)) else {
                    state.refused = true;
                    return;
                };
                let after = history.commits.iter().position(|commit| *commit == from).map_or(0, |at| at + 1);
                // Every record that verifies is replayed: none is skipped and none is stopped at.
                for &id in &history.commits[after..] {
                    state.pages |= bit(id);
                    at.replayed = true;
                }
                at = Recovering {
                    read: true,
                    from,
                    reached: history.commits.last().copied().unwrap_or(state.base),
                    fell_back: from != checkpoints[0],
                    crossed_segments: history.crossed_segments,
                    ..at
                };
                state.recovery = Some(at);
            }
            RecoveryStep::Open => {
                // Only what the checkpoint holds is known to be on disk. The session's first sync finds the rest.
                state.lock = Lock {
                    in_progress: false,
                    committed: at.reached,
                    journal_durable: at.from,
                    checkpoint: at.from,
                    previous: state.base,
                    epoch: None,
                    ready: false,
                };
                state.seen = at.reached;
                state.recovery = None;
            }
        }
    }

    /// The next thing toward starting the session, by whichever process gets there.
    fn start(&self, state: &mut State) {
        let history = state.history(false);
        if state.lock.epoch.is_none() {
            // The next record goes where reading stopped, over whatever did not verify.
            let (mut segment, mut position) = history.end;
            if segment == state.segments.len() {
                // The journal was sealed into a segment that is not there: it goes on over the seal.
                segment -= 1;
                position = state.segments[segment].cache.iter().rposition(|slot| *slot == Slot::Seal).unwrap_or(0);
            }
            state.segments[segment].cache.truncate(position);
            state.segments[segment + 1..].iter_mut().for_each(|later| later.cache.clear());
            state.tail = segment;
            if self.protocol.epoch_per_session {
                state.lock.epoch = Some(history.epoch + 1);
                state.segments[segment].cache.push(Slot::Epoch(history.epoch + 1));
                state.lock.ready = !self.protocol.epoch_synced_before_first_commit;
            } else {
                state.lock.epoch = Some(history.epoch);
                state.lock.ready = true;
            }
        } else {
            let at = state.find(Slot::Epoch(history.epoch)).expect("the session's record was appended");
            state.sync_through(at);
            // Everything recovery replayed is before that record, so the sync covers it.
            if state.within(state.lock.journal_durable, state.lock.committed) {
                state.lock.journal_durable = state.lock.committed;
            }
            state.acknowledge();
            state.lock.ready = true;
        }
    }

    fn mend(&self, state: &mut State) {
        let tail = state.tail;
        if state.last() == Some(Slot::Torn) && self.protocol.torn_tail_discarded {
            state.segments[tail].cache.pop();
        } else if let Some(orphan) = state.orphan() {
            // A whole record has its pages, which were written first: it is a commit, and is published.
            state.lock.committed = orphan;
            state.seen = orphan;
        } else {
            state.lock.in_progress = false;
        }
    }

    fn power_loss(&self, state: &mut State, journal: u8, pages: u8) {
        for (bit, at) in state.unsynced().into_iter().enumerate() {
            if journal & (1 << bit) != 0 {
                state.sync_position(at);
            }
        }
        state.segments.retain(|segment| segment.on_disk);
        state.pages_disk |= pages;
        // The page cache is gone: what is read from now on is what is on disk.
        for segment in &mut state.segments {
            segment.cache = segment.disk.clone();
        }
        state.pages = state.pages_disk;
        state.seen = 0;
        self.close(state);
    }

    /// No process is left: the lock file is not read again until recovery has rewritten it.
    fn close(&self, state: &mut State) {
        state.lock = CLOSED;
        state.tail = 0;
        state.writer = Writer::Idle;
        state.syncer = None;
        state.checkpointers = [None; 2];
        state.recovery = Some(Recovering {
            read: false,
            from: 0,
            reached: 0,
            fell_back: false,
            replayed: false,
            crossed_segments: false,
        });
    }
}

const CLOSED: Lock = Lock {
    in_progress: false,
    committed: 0,
    journal_durable: 0,
    checkpoint: 0,
    previous: 0,
    epoch: None,
    ready: false,
};

impl Model for Database {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            commits: Vec::new(),
            acknowledged: 0,
            released: 0,
            seen: 0,
            refused: false,
            reused: 0,
            spent: Spent::default(),
            base: 0,
            base_epoch: 0,
            segments: vec![Segment { on_disk: true, cache: Vec::new(), disk: Vec::new() }],
            tail: 0,
            seals: self.protocol.segment_sealed_before_roll,
            pages: 0,
            pages_disk: 0,
            // The session that made the database: its epoch is the first, and nothing was issued before it.
            lock: Lock { epoch: Some(0), ready: true, ..CLOSED },
            writer: Writer::Idle,
            syncer: None,
            checkpointers: [None; 2],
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
            let journal = state.unsynced().len();
            let pages = state.pages & !state.pages_disk;
            let fresh = state.recovery.is_some_and(|at| !at.read);
            let unmade = state.segments.iter().any(|segment| !segment.on_disk);
            // A power loss with nothing unsynced, straight after one, changes nothing.
            if !fresh || journal > 0 || pages != 0 || unmade {
                for journal in 0..(1u16 << journal) {
                    // Every subset of the commits whose pages are not yet on disk.
                    let mut kept = pages;
                    loop {
                        actions.push(Action::PowerLoss { journal: journal as u8, pages: kept });
                        if kept == 0 {
                            break;
                        }
                        kept = (kept - 1) & pages;
                    }
                }
            }
        }
        if spent.die_alls < bounds.die_alls && state.recovery.is_none_or(|at| at.read) {
            actions.push(Action::AllDie);
        }

        if let Some(at) = state.recovery {
            // Recovery holds the recovery lock: nothing else runs until it opens.
            actions.push(Action::Recover(if at.read { RecoveryStep::Open } else { RecoveryStep::Read }));
            return actions;
        }

        let writer_lock_free = state.writer == Writer::Idle && !lock.in_progress;
        if !lock.ready && writer_lock_free {
            actions.push(Action::Start);
        }
        match state.writer {
            Writer::Idle if lock.in_progress => actions.push(Action::Mend),
            Writer::Idle if lock.ready && spent.commits < bounds.commits => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Begun => actions.push(Action::WritePages),
            Writer::Paged => actions.push(Action::AppendStart),
            Writer::Appending => actions.push(Action::AppendFinish),
            Writer::Recorded(_) => actions.push(Action::Publish),
            Writer::Published => actions.push(Action::ClearWord),
        }
        match state.syncer {
            None if lock.committed != lock.journal_durable => actions.push(Action::SyncBegin),
            None => {}
            Some(_) => actions.push(Action::SyncEnd),
        }
        for (who, checkpointer) in state.checkpointers.iter().enumerate().take(self.checkpointers) {
            match *checkpointer {
                None if lock.committed != lock.checkpoint && spent.checkpoints < bounds.checkpoints => {
                    actions.push(Action::Note(who));
                }
                None => {}
                Some((_, done)) => {
                    let step = self.checkpoint_steps()[usize::from(done)];
                    // Its record is appended under the writer lock, in a session that has started.
                    if step != CheckpointStep::Append || (writer_lock_free && lock.ready) {
                        actions.push(Action::Checkpoint(who, step));
                    }
                    if step == CheckpointStep::SyncData && spent.lying_syncs < bounds.lying_syncs {
                        actions.push(Action::DataSyncLies(who));
                    }
                    if spent.deaths < bounds.deaths {
                        actions.push(Action::CheckpointerDies(who));
                    }
                }
            }
        }
        if spent.segments < bounds.segments {
            actions.push(Action::MakeSegment);
        }
        if state.segments.iter().any(|segment| !segment.on_disk) {
            actions.push(Action::SyncSegments);
        }
        if let Some(next) = state.segments.get(state.tail + 1) {
            let made = next.on_disk || !self.protocol.segment_durable_before_use;
            if made && writer_lock_free && lock.ready {
                actions.push(Action::Roll);
            }
        }
        let gate = !self.protocol.output_gate || state.within(lock.committed, state.acknowledged);
        if lock.committed != state.released && state.within(state.released, lock.committed) && gate {
            actions.push(Action::Release);
        }
        if spent.deaths < bounds.deaths && state.writer != Writer::Idle {
            actions.push(Action::WriterDies);
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        let wrong = |state: &State| -> ! { unreachable!("{action:?} in {state:?}") };
        let tail = state.tail;
        match *action {
            Action::Start => self.start(&mut state),
            Action::Begin => {
                state.spent.commits += 1;
                state.lock.in_progress = self.protocol.in_progress_word;
                state.writer = Writer::Begun;
            }
            Action::WritePages => {
                // The allocator gives out what is free as of the journal's first record, and nothing newer.
                if state.within(state.reused, state.base) {
                    state.reused = state.base;
                }
                state.writer = Writer::Paged;
            }
            Action::AppendStart => {
                state.segments[tail].cache.push(Slot::Torn);
                state.writer = Writer::Appending;
            }
            Action::AppendFinish => {
                let prev = state.lock.committed;
                let epoch = state.lock.epoch.expect("the session has started");
                state.commits.push(Born { seq: Seq { epoch, number: state.born(prev).seq.number + 1 }, prev });
                let id = state.commits.len() as Id;
                *state.segments[tail].cache.last_mut().expect("the record was begun") = Slot::Commit(id);
                // Its pages were written before it had a record.
                state.pages |= bit(id);
                state.writer = Writer::Recorded(id);
            }
            Action::Publish => {
                let Writer::Recorded(id) = state.writer else { wrong(&state) };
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
                if let Some(at) = state.find(Slot::Commit(noted)) {
                    state.sync_through(at);
                }
                let publish = if self.protocol.sync_publishes_what_it_noted { noted } else { state.lock.committed };
                if state.within(state.lock.journal_durable, publish) {
                    state.lock.journal_durable = publish;
                }
                state.acknowledge();
            }
            Action::Note(who) => {
                state.spent.checkpoints += 1;
                state.checkpointers[who] = Some((state.lock.committed, 0));
            }
            Action::Checkpoint(who, step) => {
                let (noted, done) = state.checkpointers[who].expect("a checkpoint is running");
                let goes_on = self.checkpoint(&mut state, noted, step);
                let last = usize::from(done) + 1 == self.checkpoint_steps().len();
                state.checkpointers[who] = if last || !goes_on { None } else { Some((noted, done + 1)) };
            }
            Action::DataSyncLies(who) => {
                let (noted, done) = state.checkpointers[who].expect("a checkpoint is running");
                state.spent.lying_syncs += 1;
                state.checkpointers[who] = Some((noted, done + 1));
            }
            Action::MakeSegment => {
                state.spent.segments += 1;
                state.segments.push(Segment { on_disk: false, cache: Vec::new(), disk: Vec::new() });
            }
            Action::SyncSegments => state.segments.iter_mut().for_each(|segment| segment.on_disk = true),
            Action::Roll => {
                if self.protocol.segment_sealed_before_roll {
                    state.segments[tail].cache.push(Slot::Seal);
                }
                state.tail += 1;
            }
            Action::Release => state.released = state.lock.committed,
            Action::WriterDies => {
                state.spent.deaths += 1;
                state.writer = Writer::Idle;
            }
            Action::CheckpointerDies(who) => {
                state.spent.deaths += 1;
                state.checkpointers[who] = None;
            }
            Action::AllDie => {
                state.spent.die_alls += 1;
                self.close(&mut state);
            }
            Action::PowerLoss { journal, pages } => {
                state.spent.power_losses += 1;
                self.power_loss(&mut state, journal, pages);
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
            && state.lock.ready
            && state.syncer.is_none()
            && state.checkpointers.iter().all(Option::is_none)
    }

    /// Recovery never refuses the files a crash left.
    pub fn every_crash_opens(state: &State) -> bool {
        !state.refused
    }

    /// No two commits were ever given the same sequence number.
    pub fn no_sequence_number_is_issued_twice(state: &State) -> bool {
        let seqs = &state.commits;
        seqs.iter().enumerate().all(|(at, born)| seqs[..at].iter().all(|earlier| earlier.seq != born.seq))
    }

    /// Every commit acknowledged durable is in the journal as the disk has it, or is before its first record.
    pub fn what_is_acknowledged_is_on_disk(state: &State) -> bool {
        state.recovery.is_some()
            || state.within(state.acknowledged, state.base)
            || state.history(true).commits.contains(&state.acknowledged)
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

    /// An open puts nothing on disk, and where it has nothing to replay it writes nothing at all.
    pub fn an_open_syncs_nothing(before: &State, action: &Action, after: &State) -> bool {
        let Action::Recover(_) = action else { return true };
        let replayed = after.recovery.or(before.recovery).is_some_and(|at| at.replayed);
        before.on_disk() == after.on_disk()
            && before.segments == after.segments
            && (replayed || before.pages == after.pages)
    }

    /// A writer died at each step of a commit, each left for the next writer to find.
    pub mod a_writer_died {
        use super::super::{Slot, State, Writer};

        fn left(state: &State) -> bool {
            state.recovery.is_none() && state.writer == Writer::Idle && state.lock.in_progress
        }

        /// Before any of its record: with or without its pages written, which leave no trace.
        pub fn before_its_record(state: &State) -> bool {
            left(state) && state.orphan().is_none() && state.last() != Some(Slot::Torn) && {
                state.last() != Some(Slot::Commit(state.lock.committed)) || state.lock.committed == 0
            }
        }

        /// With part of its record written.
        pub fn mid_record(state: &State) -> bool {
            left(state) && state.last() == Some(Slot::Torn)
        }

        /// With its record whole and nothing published.
        pub fn before_publishing(state: &State) -> bool {
            left(state) && state.orphan().is_some()
        }

        /// Published, with the word still set.
        pub fn before_clearing_the_word(state: &State) -> bool {
            left(state) && state.lock.committed != 0 && state.last() == Some(Slot::Commit(state.lock.committed))
        }
    }

    /// Recovery started from the checkpoint before the newest, because the newest did not verify.
    pub fn recovery_falls_back(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.fell_back)
    }

    /// Recovery started from a checkpoint that was not the empty database and replayed past it.
    pub fn recovery_replays_after_a_checkpoint(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.read && at.from != 0 && at.replayed)
    }

    /// Recovery found a checkpoint at the journal's end and had nothing to replay: what a clean close leaves.
    pub fn recovery_finds_nothing_to_do(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.read && at.from != 0 && at.reached == at.from)
    }

    /// Recovery read commits from more than one segment.
    pub fn recovery_reads_across_segments(state: &State) -> bool {
        state.recovery.is_some_and(|at| at.crossed_segments)
    }

    /// Two checkpoints are under way at once.
    pub fn two_checkpoints_overlap(state: &State) -> bool {
        state.checkpointers.iter().all(Option::is_some)
    }

    /// A commit that was published is gone after a power loss, and the database is open again.
    pub fn a_power_loss_loses_a_commit(state: &State) -> bool {
        state.recovery.is_none()
            && state.spent.power_losses > 0
            && (1..=state.commits.len() as u8).any(|id| !state.within(id, state.lock.committed))
    }

    /// The disk holds a record past the journal's end as the cache has it: one that did not verify, and that the
    /// session's first record was written over.
    pub fn a_record_that_did_not_verify_is_written_over(state: &State) -> bool {
        state.recovery.is_none()
            && state.spent.power_losses > 0
            && state.segments.iter().any(|segment| {
                segment.disk.iter().zip(&segment.cache).any(|(disk, cache)| disk != cache && *disk != Slot::Torn)
            })
    }

    /// Recovery was itself cut short and ran again.
    pub fn recovery_is_cut_short(state: &State) -> bool {
        state.recovery.is_some_and(|at| !at.read) && state.spent.power_losses + state.spent.die_alls >= 2
    }

    /// A commit made in a later session than the first.
    pub fn a_commit_follows_a_recovery(state: &State) -> bool {
        state.commits.iter().any(|born| born.seq.epoch > 0)
    }

    /// A session was opened and read from before anything was written to start it.
    pub fn a_session_is_open_and_not_started(state: &State) -> bool {
        state.recovery.is_none() && state.lock.epoch.is_none()
    }

    /// The journal has been trimmed.
    pub fn the_journal_is_trimmed(state: &State) -> bool {
        state.base != 0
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

    const NONE: Bounds =
        Bounds { commits: 0, checkpoints: 0, deaths: 0, die_alls: 0, power_losses: 0, lying_syncs: 0, segments: 0 };

    /// Everything the claims say, of one database.
    fn check(database: &Database) -> Check<'_, Database> {
        Check::new(database)
            .may_end(holds::at_rest)
            .always("every crash opens", holds::every_crash_opens)
            .always("no sequence number is issued twice", holds::no_sequence_number_is_issued_twice)
            .always("what is acknowledged durable is on disk", holds::what_is_acknowledged_is_on_disk)
            .step("no acknowledged commit is lost", holds::no_acknowledged_commit_is_lost)
            .step("nothing released is lost", holds::nothing_released_is_lost)
            .step("only a power loss loses a commit", holds::only_a_power_loss_loses_a_commit)
            .step("a published commit is not taken back", holds::a_published_commit_is_not_taken_back)
            .step("an open syncs nothing", holds::an_open_syncs_nothing)
            .limit(12_000_000)
    }

    fn design(bounds: Bounds) -> Database {
        Database { protocol: Protocol::DESIGN, bounds, checkpointers: 1 }
    }

    /// The run held, and how much it visited is said where `--nocapture` shows it.
    fn held(name: &str, report: Report<Database>) {
        report.assert_holds();
        eprintln!("journal: {name}: {} states, depth {}", report.states, report.depth);
    }

    fn rests_or_refuses(state: &State) -> bool {
        holds::at_rest(state) || !holds::every_crash_opens(state)
    }

    /// One property alone, so that a run without a rule says which claim that rule holds up.
    fn always(database: &Database, property: &'static str, holds: fn(&State) -> bool) -> String {
        broken(Check::new(database).may_end(rests_or_refuses).always(property, holds).limit(12_000_000).run())
    }

    fn step(database: &Database, property: &'static str, holds: fn(&State, &super::Action, &State) -> bool) -> String {
        broken(Check::new(database).may_end(rests_or_refuses).step(property, holds).limit(12_000_000).run())
    }

    /// The property a run broke and how it got there, or what else the run found.
    fn broken(report: Report<Database>) -> String {
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("journal: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("journal:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    fn without(rule: fn(&mut Protocol), bounds: Bounds) -> Database {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Database { protocol, bounds, checkpointers: 1 }
    }

    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    // holds: sequence.never-reissued
    #[test]
    fn a_process_dying_at_any_step_loses_nothing() {
        let database = design(Bounds { commits: 3, checkpoints: 2, deaths: 2, die_alls: 1, ..NONE });
        let report = check(&database)
            .sometimes("a writer died before its record", a_writer_died::before_its_record)
            .sometimes("a writer died mid-record", a_writer_died::mid_record)
            .sometimes("a writer died before publishing", a_writer_died::before_publishing)
            .sometimes("a writer died before clearing the word", a_writer_died::before_clearing_the_word)
            .sometimes("recovery replays after a checkpoint", holds::recovery_replays_after_a_checkpoint)
            .sometimes("recovery finds nothing to do", holds::recovery_finds_nothing_to_do)
            .sometimes("a session is open and not started", holds::a_session_is_open_and_not_started)
            .sometimes("the journal is trimmed", holds::the_journal_is_trimmed)
            .sometimes("a reader releases", holds::a_reader_releases)
            .run();
        held("deaths", report);
    }

    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    // holds: sequence.never-reissued
    #[test]
    fn a_power_loss_at_any_step_opens_to_a_durable_prefix() {
        let database = design(Bounds { commits: 3, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE });
        let report = check(&database)
            .sometimes("recovery replays after a checkpoint", holds::recovery_replays_after_a_checkpoint)
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .sometimes("a writer died mid-record", a_writer_died::mid_record)
            .sometimes("the journal is trimmed", holds::the_journal_is_trimmed)
            .sometimes("a reader releases", holds::a_reader_releases)
            .run();
        held("one power loss", report);
    }

    // holds: commit.durable-prefix
    // holds: sequence.never-reissued
    #[test]
    fn a_second_crash_during_or_after_recovery_opens_to_a_durable_prefix() {
        let database = design(Bounds { commits: 3, checkpoints: 1, die_alls: 1, power_losses: 2, ..NONE });
        let report = check(&database)
            .sometimes("recovery is cut short", holds::recovery_is_cut_short)
            .sometimes("a commit follows a recovery", holds::a_commit_follows_a_recovery)
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .sometimes(
                "a record that did not verify is written over",
                holds::a_record_that_did_not_verify_is_written_over,
            )
            .run();
        held("two power losses", report);
    }

    // holds: commit.durable-prefix
    // holds: checkpoint.stalled-blocks-none
    #[test]
    fn two_checkpointers_need_no_protocol_between_them() {
        let bounds = Bounds { commits: 3, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE };
        let database = Database { checkpointers: 2, ..design(bounds) };
        let report = check(&database)
            .sometimes("two checkpoints overlap", holds::two_checkpoints_overlap)
            .sometimes("the journal is trimmed", holds::the_journal_is_trimmed)
            .run();
        held("two checkpointers", report);
    }

    // holds: commit.durable-prefix
    #[test]
    fn a_journal_in_two_segments_opens_to_a_durable_prefix() {
        let bounds = Bounds { commits: 3, checkpoints: 1, power_losses: 1, segments: 1, ..NONE };
        let report = check(&design(bounds))
            .sometimes("recovery reads across segments", holds::recovery_reads_across_segments)
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .run();
        held("two segments", report);
    }

    // holds: open.syncs-nothing
    #[test]
    fn an_open_after_every_process_died_reads_the_page_cache_and_loses_nothing() {
        let bounds = Bounds { commits: 2, checkpoints: 2, die_alls: 1, power_losses: 1, ..NONE };
        let report = check(&design(bounds))
            .sometimes("recovery finds nothing to do", holds::recovery_finds_nothing_to_do)
            .sometimes("a session is open and not started", holds::a_session_is_open_and_not_started)
            .run();
        held("every process dying, then the power", report);
    }

    /// A sync of the data file that lies, once: the checkpoint recorded after it does not verify, and recovery
    /// starts from the one before. Nothing acknowledged is lost, because no commit's durability rests on the data
    /// file.
    // holds: commit.durable-prefix
    #[test]
    fn a_sync_of_the_data_file_that_lies_costs_a_longer_replay() {
        let bounds = Bounds { commits: 3, checkpoints: 3, deaths: 1, power_losses: 1, lying_syncs: 1, ..NONE };
        let report = check(&design(bounds)).sometimes("recovery falls back", holds::recovery_falls_back).run();
        held("a lying sync of the data file", report);
    }

    #[test]
    fn a_lying_sync_loses_the_database_if_the_journal_was_trimmed_to_the_newest_checkpoint() {
        let bounds = Bounds { commits: 3, checkpoints: 2, power_losses: 1, lying_syncs: 1, ..NONE };
        let database = without(|rules| rules.trimmed_to_previous_checkpoint = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn trimming_to_the_newest_checkpoint_is_safe_while_every_sync_is_honest() {
        let bounds = Bounds { commits: 3, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.trimmed_to_previous_checkpoint = false, bounds);
        held("trimmed to the newest", check(&database).run());
    }

    /// The previous checkpoint covers one that does not verify. It does not cover a protocol that records every
    /// checkpoint before its sync: the next checkpoint trims to one that was never synced.
    #[test]
    fn a_checkpoint_recorded_before_its_sync_every_time_is_refused() {
        let bounds = Bounds { commits: 3, checkpoints: 3, deaths: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.data_synced_before_checkpoint_record = false, bounds);
        assert_eq!(always(&database, "every crash opens", holds::every_crash_opens), "every crash opens");
    }

    #[test]
    fn without_an_epoch_record_a_sequence_number_lost_to_a_power_loss_is_issued_again() {
        let database = without(|rules| rules.epoch_per_session = false, Bounds { commits: 2, power_losses: 1, ..NONE });
        let property = "no sequence number is issued twice";
        assert_eq!(always(&database, property, holds::no_sequence_number_is_issued_twice), property);
    }

    #[test]
    fn an_epoch_record_not_synced_before_the_first_commit_is_started_twice() {
        let bounds = Bounds { commits: 2, power_losses: 2, ..NONE };
        let database = without(|rules| rules.epoch_synced_before_first_commit = false, bounds);
        let property = "no sequence number is issued twice";
        assert_eq!(always(&database, property, holds::no_sequence_number_is_issued_twice), property);
    }

    #[test]
    fn a_segment_used_before_its_creation_is_synced_takes_acknowledged_commits_with_it() {
        let bounds = Bounds { commits: 2, power_losses: 1, segments: 1, ..NONE };
        let database = without(|rules| rules.segment_durable_before_use = false, bounds);
        let property = "what is acknowledged durable is on disk";
        assert_eq!(always(&database, property, holds::what_is_acknowledged_is_on_disk), property);
    }

    #[test]
    fn a_segment_left_without_a_seal_hides_the_next_one_behind_what_did_not_verify() {
        let bounds = Bounds { commits: 3, power_losses: 1, segments: 1, ..NONE };
        let database = without(|rules| rules.segment_sealed_before_roll = false, bounds);
        let property = "what is acknowledged durable is on disk";
        assert_eq!(always(&database, property, holds::what_is_acknowledged_is_on_disk), property);
    }

    #[test]
    fn a_sync_that_publishes_what_it_finds_acknowledges_a_record_not_on_disk() {
        let database = without(|rules| rules.sync_publishes_what_it_noted = false, Bounds { commits: 2, ..NONE });
        let property = "what is acknowledged durable is on disk";
        assert_eq!(always(&database, property, holds::what_is_acknowledged_is_on_disk), property);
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
    fn without_the_output_gate_what_a_reader_released_is_lost() {
        let database = without(|rules| rules.output_gate = false, Bounds { commits: 1, power_losses: 1, ..NONE });
        let property = "nothing released is lost";
        assert_eq!(step(&database, property, holds::nothing_released_is_lost), property);
    }
}
