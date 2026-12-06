//! Commit, durability, checkpoint and recovery, with a process dying or the power going at every step.
//!
//! The model follows `docs/design.md`, Commit, durability and recovery, step for step. The journal is the only
//! root: a commit, a checkpoint and the start of a session are all records in it, and the data file holds pages and
//! nothing that says where the database is. What the model keeps of the system:
//!
//! - **The journal**, segment by segment and position by position, as it is in the page cache and as it is on
//!   disk. A transaction is one record or several, the last of them its commit. Every record is chained to the one
//!   before it, whatever its kind, and a reader is given nothing but the
//!   segments it finds: where to start, which checkpoint to take and which epoch is newest are read, not known.
//!   The journal is written only at its tail, and what lies past the tail stays where it was until it is written
//!   over.
//! - **The directory.** A segment's creation and its deletion each reach the disk only with a sync of the
//!   directory. After a power loss a segment made since the last one may be gone, and one deleted since may be
//!   back, each on its own.
//! - **The data file**: for each commit, whether all its pages are there, in the cache and on disk. A power loss
//!   keeps any subset of the commits whose pages were not yet synced, and any subset of the journal positions.
//! - **The lock file**: the in-progress word, the tail and the head of the chain, the committed, durable and
//!   checkpoint sequence numbers, the session's epoch. It survives a death and not a power loss, and recovery never
//!   reads it.
//! - **The processes**: one writer at a time (the writer lock), a syncer, one or two checkpointers, readers that
//!   release output, and recovery.
//!
//! A checkpointer appends its record as a writer appends a commit's: it takes the writer lock, sets the
//! in-progress word, and its record can be torn by a death or a loss of power like any. The next holder of the
//! lock writes over a torn one and leaves a whole one, which publishes nothing by being there.
//!
//! **What an open says it restored** (`Db::restored`, `docs/plan.md`). A recovering open says it restored when it
//! finds what a write cut short past where reading stopped: anything but zeros within [`Database::window`]
//! positions. A record written over another may be shorter than it and leave the end of it after, so the model
//! has a write over anything but zeros or its own first part leave what follows not zeros. The journal is kept
//! zeros past the tail wherever no write is cut short: a recovering open that found a cut zeros the journal past
//! where reading stopped, a mend zeros it past the tail, a writer that gives up zeros what it wrote, a session's
//! first write zeros past its tail before its epoch record, and the last process to close syncs zeros it has not.
//! A sync puts on disk the zeros that were there as it began, in the segments up to the one it syncs through. The
//! checks: an open after the last process closed with nothing under way says nothing, whatever came before and
//! whether or not the power went after; an open says it restored only when a crash since the last open cut a write
//! short, or the power took zeros not yet on disk; and an open after every process died, cutting a write short,
//! says it restored. Each with one, two and three
//! positions looked at, and the rest of the segment: a record's most is somewhere between, and in these runs nothing
//! but zeros lies further than four positions past where an open's reading stopped, which they hold, so a window of
//! four or more sees what the rest of the segment does and every window is checked.
//!
//! What it leaves out: what a commit holds (a commit is its place in a history), page reuse (`reclaim.rs`), staged
//! values (`staging.rs`), a failed write, a sync of the journal that lies, and damage to the medium. A sync of the
//! data file that lies is in: it is the fault the previous checkpoint is kept for. A writer that gives up is in,
//! for what it leaves past the tail.
//!
//! What the checks keep apart from all that: what a caller was told is durable and what a reader released, which
//! outlast every crash; how many records each transaction wrote, which a reader of the journal can only count;
//! and what has happened. No step reads any of it. A reader's output gate goes by the durable number in the lock
//! file, and a reader is a process, gone with the rest when all die.
//!
//! One thing stands for more than the kernel has. Two commits are compared by whether one is in the other's
//! history (`System::within`), where the kernel compares their sequence numbers. The two agree while the
//! commits compared lie on one history and no sequence number is issued twice, which is itself checked.
//!
//! [`Protocol`] is the design, one field per rule; a rule set to `false` is the design without it, which is how a
//! test shows the rule is needed.

use crate::explore::{Parted, Whole};

/// A commit, numbered as it was appended: 0 is the empty database. An id is never used twice, so it names one
/// commit across every crash, which a sequence number is only claimed to.
pub type Id = u8;

/// What stands for a record's chain hash: its own number, never used twice, and the number of the record it
/// follows.
type Serial = u8;

/// A sequence number: the session it was issued in, and the commit's place in its history.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Seq {
    /// The session, counted from the first: each starts with a record of its own.
    pub epoch: u8,
    /// One more than the commit before it.
    pub number: u8,
}

/// What a commit's record carries of where the commit stands.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Born {
    seq: Seq,
    prev: Id,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Kind {
    /// A record of a transaction that is not its last: it commits nothing by itself.
    Part,
    /// A transaction's last record, and the only one of a small transaction.
    Commit(Id),
    /// The data file, synced, holds the tree as of this commit. It carries that commit's sequence number and roots.
    Checkpoint(Id),
    /// A session starts. It numbers nothing: the epoch is durable before anything of it is numbered.
    Epoch,
    /// The journal goes on in the next segment. Whatever this segment holds after it is not read.
    Seal,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Record {
    serial: Serial,
    follows: Serial,
    /// The epoch of the session that appended it.
    epoch: u8,
    /// The durable sequence number published when it was appended.
    durable: Id,
    kind: Kind,
}

/// One position of the journal.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Whole(Record),
    /// Part of a record, or nothing that verifies.
    Torn,
    /// Zeros: what a segment holds where nothing has been written into it, and where what was written has been
    /// zeroed.
    Zero,
}

/// Whether a position holds zeros: one past the end of what a segment holds does.
fn zeros(slot: Option<&Slot>) -> bool {
    matches!(slot, None | Some(Slot::Zero))
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Segment {
    /// Its place in the journal: one more than the segment before it.
    number: u8,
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
    /// The tail goes back over a transaction whose commit record is missing, and never steps past a record that
    /// is not whole: what was written of it is written over.
    pub unfinished_written_over: bool,
    /// A sync publishes as durable the committed sequence number it noted before it began, not the one it finds
    /// when it returns.
    pub sync_publishes_what_it_noted: bool,
    /// A reader releases what it read only once the commit it read is acknowledged durable.
    pub output_gate: bool,
    /// A checkpoint syncs the data file before it appends its record.
    pub data_synced_before_checkpoint_record: bool,
    /// A checkpoint appends its record only once its commit is published durable. A record read from the page
    /// cache, after every process has died, then says nothing of a commit that is not on disk.
    pub checkpoint_record_of_a_durable_commit: bool,
    /// The journal is trimmed, and pages are reused, up to the commit of the checkpoint before the newest, not up
    /// to the newest's.
    pub trimmed_to_previous_checkpoint: bool,
    /// A session's first record is an epoch record, one more than any epoch the journal holds.
    pub epoch_per_session: bool,
    /// That record is synced before the session's first commit begins.
    pub epoch_synced_before_first_commit: bool,
    /// The journal moves into a new segment only once the segment's creation is synced.
    pub segment_durable_before_use: bool,
    /// The journal leaves a segment by a seal record, and is read into the next segment only through one.
    pub segment_sealed_before_roll: bool,
    /// Reading starts at the run of consecutive segments that ends at the highest-numbered one, not at the
    /// lowest-numbered segment there is.
    pub read_from_the_newest_run: bool,
    /// A segment is made only once the creation of every segment before it is synced.
    pub segments_made_one_at_a_time: bool,
    /// Recovery publishes as durable the later of the checkpoint's commit and the durable number the last record
    /// it read carries. Without this it publishes the checkpoint's commit, and the session's first sync finds the
    /// rest.
    pub durable_from_the_last_record: bool,
    /// A session's epoch commit, which says where the epoch before it ended (`epochs.rs`), is its first commit
    /// once its epoch record is synced, numbered in an epoch that is durable. Here that is the writer's first
    /// commit of the session, as any other: nothing else distinguishes it in this model. Without the rule it is
    /// appended with the record and numbered before the epoch is durable.
    pub numbered_once_the_epoch_is_durable: bool,
    /// Recovery tries checkpoints newest commit first. Without this it tries them in the order their records
    /// lie, the last first, and a record can lie after one of a later commit.
    pub checkpoints_tried_by_commit: bool,
    /// Recovery starts only from a checkpoint whose tree verifies: no writer has reused its pages. In the kernel
    /// that is every page held to the checksum its parent has.
    pub checkpoint_tree_verified: bool,
    /// A recovering open that found a write cut short past where reading stopped zeros the journal past there,
    /// before it is handed out: the rest of that segment, and every segment after it.
    pub an_open_zeroes_what_it_found_cut: bool,
    /// A mend that goes back over a dead writer's records, or over a record at the tail that is not whole, zeros
    /// the journal past the tail: the rest of its segment, and every segment after it.
    pub a_mend_zeroes_what_it_writes_over: bool,
    /// A writer that gives up part-way goes back to where it began and zeros what it wrote, to the furthest place
    /// it wrote.
    pub a_give_up_zeroes_what_it_wrote: bool,
    /// The last process to close, having zeroed and not synced since, syncs the journal.
    pub a_close_syncs_its_zeros: bool,
    /// A session's first write zeros the journal past the tail, the rest of its segment and every segment after
    /// it, before it appends its epoch record: what lies past where an open looked may be what a write cut short
    /// left, in that segment or in the next, and the session's records would reach it. The zeros reach the disk as
    /// any do, with the next sync of their segment (the epoch record's, for its own) or by the close.
    pub a_session_zeroes_past_its_tail_before_its_first_record: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        in_progress_word: true,
        unfinished_written_over: true,
        sync_publishes_what_it_noted: true,
        output_gate: true,
        data_synced_before_checkpoint_record: true,
        checkpoint_record_of_a_durable_commit: true,
        trimmed_to_previous_checkpoint: true,
        epoch_per_session: true,
        epoch_synced_before_first_commit: true,
        segment_durable_before_use: true,
        segment_sealed_before_roll: true,
        read_from_the_newest_run: true,
        segments_made_one_at_a_time: true,
        durable_from_the_last_record: true,
        numbered_once_the_epoch_is_durable: true,
        checkpoints_tried_by_commit: true,
        checkpoint_tree_verified: true,
        an_open_zeroes_what_it_found_cut: true,
        a_mend_zeroes_what_it_writes_over: true,
        a_give_up_zeroes_what_it_wrote: true,
        a_close_syncs_its_zeros: true,
        a_session_zeroes_past_its_tail_before_its_first_record: true,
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
    /// Records written by transactions before their commit records.
    pub parts: u8,
    /// Transactions a writer gives up part-way, having written some of their records.
    pub give_ups: u8,
    /// Times the last process closes the database with nothing under way.
    pub clean_closes: u8,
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
    /// How many positions past where reading stopped an open looks at for what a write cut short left there,
    /// within that segment: [`ALL`] for the rest of it. The kernel looks at a record's most, which is one position
    /// when the record there is as long as a record can be, and many when the records there are short.
    pub window: usize,
}

/// A window of the whole rest of the segment.
pub const ALL: usize = usize::MAX;

/// How much of the [`Bounds`] has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    checkpoints: u8,
    deaths: u8,
    die_alls: u8,
    power_losses: u8,
    lying_syncs: u8,
    segments: u8,
    parts: u8,
    give_ups: u8,
    clean_closes: u8,
}

/// The lock file's shared memory.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Lock {
    in_progress: bool,
    /// Where the next record goes, as a segment and a position in it, and the record it will follow.
    tail: (usize, usize),
    head: Serial,
    /// The tail and the head as the transaction in progress found them.
    began: ((usize, usize), Serial),
    /// The commit whose roots are published.
    committed: Id,
    /// The commit the journal is published as synced through.
    journal_durable: Id,
    /// The commits of the newest checkpoint published as durable and of the one before it.
    checkpoint: Id,
    previous: Id,
    /// The commit pages may be reused up to.
    pin: Id,
    /// The session's epoch, once its record is appended, and whether that record is known synced.
    epoch: Option<u8>,
    ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    /// Holds the writer lock; the word is set.
    Begun,
    /// Its pages are in the data file, and it has written this many records short of its commit record.
    Paged(u8),
    /// Part of its commit record is in the journal.
    Appending(u8),
    /// Its record is whole, or it is a dead writer's whole record that this writer has replayed.
    Recorded(Id),
    Published,
}

/// A step of a checkpoint, in the order [`Database::checkpoint_steps`] gives.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CheckpointStep {
    /// Sync the data file.
    SyncData,
    /// Take the writer lock and set the in-progress word, as a writer does, unless a checkpoint as new is
    /// already published, which ends the checkpoint.
    Lock,
    /// Part of the checkpoint's record is in the journal.
    AppendStart,
    /// The rest of it is.
    AppendFinish,
    /// Clear the word and let the lock go.
    Unlock,
    /// Sync the journal through that record.
    SyncJournal,
    /// Publish the checkpoint.
    Publish,
    /// Let pages be reused up to the commit the rules allow, and delete the segments wholly before its record.
    Trim,
}

/// A step of recovery. There are two, and neither syncs.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum RecoveryStep {
    /// Read the journal, take the newest checkpoint whose pages verify, and replay what follows its commit.
    Read,
    /// Publish the recovered state and let processes in.
    Open,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Recovering {
    read: bool,
    /// The checkpoint started from, the one before it, and the commit reached.
    from: Id,
    older: Id,
    reached: Id,
    /// Where reading stopped, the last record read, and the newest epoch any record carried.
    end: (usize, usize),
    head: Serial,
    epoch: u8,
    /// It started from a checkpoint that is not the newest the journal records.
    fell_back: bool,
    /// The durable number the last record read carries.
    durable: Id,
    /// It found what a write cut short past where reading stopped: what it says it restored.
    restored: bool,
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
    /// A record of the transaction that is not its last reaches the journal.
    AppendPart,
    /// Part of the commit's record reaches the journal.
    AppendStart,
    /// The rest of it does (commit step 3).
    AppendFinish,
    /// The roots and the committed sequence number are published (commit step 4).
    Publish,
    /// The in-progress word is cleared and the lock released (commit step 4).
    ClearWord,
    /// The writer gives up part-way, with some of its records written: the tail goes back to where it began, and
    /// it lets the lock go.
    GiveUp,
    /// The last process closes the database with nothing under way. Its checkpoint, if there is anything newer to
    /// take one of, syncs the journal; the record itself is left out, since what it changes is what the next open
    /// replays.
    CleanClose,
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
    /// The directory is synced: every segment made is there to stay, and every segment deleted is gone.
    SyncDirectory,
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
        journal: u16,
        /// The commits whose unsynced pages all reach the disk, a bit each.
        pages: u8,
        /// The deleted segments that are back, a bit each.
        back: u8,
        /// The segments whose creation was not synced that are there all the same, a bit each.
        made: u8,
    },
    /// Recovery's next step.
    Recover(RecoveryStep),
}

/// What the system holds: the journal and its directory, the data file, the lock file, and where each process is.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    /// What each commit's record carries: its sequence number, and the commit it follows.
    commits: Vec<Born>,
    /// Recovery found no checkpoint it could start from.
    refused: bool,
    /// The newest commit a writer has reused pages up to: no tree before it is whole.
    reused: Id,
    /// The last serial given out.
    serials: Serial,
    // The journal: its segments in order, and those deleted whose deletion is not yet on disk.
    segments: Vec<Segment>,
    deleted: Vec<Segment>,
    /// The two rules reading the journal depends on, here because a property reads it too.
    seals: bool,
    newest_run: bool,
    /// Whether records carry the durable number: only when recovery reads it, since otherwise it only tells
    /// states apart that the run cannot.
    carries_durable: bool,
    // The data file: the commits whose pages are all there, a bit each, in the cache and on disk.
    pages: u8,
    pages_disk: u8,
    lock: Lock,
    writer: Writer,
    /// The commit a running sync noted, and where the zeros were that were not yet on disk as it began: the segment's
    /// number and the position.
    syncer: Option<Id>,
    syncer_zeros: Vec<(u8, usize)>,
    /// For each checkpointer: the commit it noted, and how many steps it has done.
    checkpointers: [Option<(Id, u8)>; 2],
    /// The commit at which a reader of this session last released what it read.
    reader: Id,
    /// `None` while the database is open.
    recovery: Option<Recovering>,
}

/// What the checks keep: what callers were told, across every crash, and what has happened.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// How many records each commit's transaction wrote before its commit record.
    parts: Vec<u8>,
    /// The newest commit a caller was told is durable.
    acknowledged: Id,
    /// The newest commit a reader released what it read at.
    released: Id,
    /// The newest commit published since the power last went.
    seen: Id,
    /// Recovery replayed a transaction it had not read all the records of.
    corrupt: bool,
    /// A transaction went on into the next segment, and one was left unfinished and written over.
    crossed_a_seal: bool,
    wrote_over_unfinished: bool,
    /// A deleted segment has come back after a power loss, and one whose creation was not synced has stayed.
    came_back: bool,
    stayed: bool,
    /// A writer has replayed a dead writer's record.
    mended: bool,
    /// A checkpointer died holding the writer lock, its record torn (`Some(false)`) or whole (`Some(true)`), and
    /// the next holder of the lock has not yet mended what it left.
    checkpointer_left: Option<bool>,
    /// The next holder of the lock mended what a dead checkpointer left: a torn record, written over; and a whole
    /// one, left.
    mended_a_torn_checkpoint: bool,
    left_a_whole_checkpoint: bool,
    /// The power went while a checkpointer had part of its record in the journal.
    power_lost_mid_checkpoint_record: bool,
    /// No sync of the journal has returned since the last recovery opened.
    unsynced_since_recovery: bool,
    /// A reader let out what it read past the checkpoint recovery started from, with no sync since.
    released_past_the_checkpoint_before_a_sync: bool,
    /// The commits a checkpoint of was ever published, a bit each.
    published: u8,
    /// A recovery started from, or kept as the one before, a checkpoint no checkpointer published.
    recovered_by_an_unpublished_checkpoint: bool,
    /// A recovery started from a checkpoint whose pages a writer had reused: a tree that is not whole.
    started_from_a_reused_tree: bool,
    /// What the recovery under way found as it read.
    found: Found,
    /// Since the last open, a crash cut a write short: what was written of a transaction with no commit record, or
    /// a record not whole, was there as every process died or the power went; or the power took a record that was
    /// written.
    cut: bool,
    /// The last crash was every process dying, and it cut a write short.
    cut_as_all_died: bool,
    /// Since the last open, the power took zeros that were not on disk.
    zeros_lost: bool,
    /// The last process closed with nothing under way, and no open has been made since.
    closed_clean: bool,
}

/// What a recovery found on the way, for the checks that it did.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Found {
    replayed: bool,
    crossed_segments: bool,
    mid_chain: bool,
    unfinished: bool,
    replayed_parts: bool,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

/// What the journal says, read by someone who is given only its segments.
struct History {
    /// The commits whose commit records were read, in order, and how many records of its transaction were read
    /// before each.
    commits: Vec<Id>,
    parts: Vec<u8>,
    /// The commits of the checkpoints it records, in order.
    checkpoints: Vec<Id>,
    /// The newest epoch of any record read.
    epoch: u8,
    /// The durable sequence number the last record read carries.
    durable: Id,
    /// Where reading stopped, which is where the next record goes, and the last record read.
    end: (usize, usize),
    head: Serial,
    /// Whether commits were read from more than one segment.
    crossed_segments: bool,
    /// Whether reading started at a record that follows one not there to read.
    mid_chain: bool,
    /// Whether reading ended in a transaction with no commit record.
    unfinished: bool,
}

/// What recovery makes of the journal: where it starts, and what it replays from there.
struct Reading {
    history: History,
    /// The checkpoint started from, and the one before it.
    from: Id,
    older: Id,
    /// It started from a checkpoint that is not the newest the journal records.
    fell_back: bool,
    /// The commits replayed, in order, and how many records of each one's transaction were read before its commit
    /// record.
    replay: Vec<(Id, u8)>,
}

/// What the next writer finds a dead one to have left, and so what it does about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mending {
    /// A whole commit record, never published: it is a commit, and is replayed.
    Replays(Id),
    /// A transaction with no commit record: the tail goes back to where it began.
    GoesBack,
    /// Without the rule, a torn record that the tail steps over.
    StepsOver,
    /// Nothing more: the word is cleared.
    Clears,
}

fn bit(id: Id) -> u8 {
    1 << (id - 1)
}

impl System {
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

    /// Where the record of `kind` is in the live journal, before the tail.
    /// Where the record of a commit is: a commit record, or an epoch commit's.
    fn find_commit(&self, commit: Id) -> Option<(usize, usize)> {
        self.find(Kind::Commit(commit))
    }

    fn find(&self, kind: Kind) -> Option<(usize, usize)> {
        let (tail, end) = self.lock.tail;
        self.segments.iter().enumerate().take(tail + 1).rev().find_map(|(segment, held)| {
            let live = if segment == tail { end.min(held.cache.len()) } else { held.cache.len() };
            held.cache[..live]
                .iter()
                .rposition(|slot| matches!(slot, Slot::Whole(record) if record.kind == kind))
                .map(|position| (segment, position))
        })
    }

    /// Read the journal as the cache has it, or as the disk does.
    fn history(&self, on_disk: bool) -> History {
        let mut history = History {
            commits: Vec::new(),
            parts: Vec::new(),
            checkpoints: Vec::new(),
            epoch: 0,
            durable: 0,
            end: (0, 0),
            head: 0,
            crossed_segments: false,
            mid_chain: false,
            unfinished: false,
        };
        let there: Vec<(usize, &Segment)> =
            self.segments.iter().enumerate().filter(|(_, segment)| !on_disk || segment.on_disk).collect();
        // The run of consecutive segments that ends at the highest-numbered one: a lower segment the other side of
        // a gap is one whose deletion did not reach the disk.
        let mut first = 0;
        if self.newest_run {
            for at in (1..there.len()).rev() {
                if there[at].1.number != there[at - 1].1.number + 1 {
                    first = at;
                    break;
                }
            }
        }
        let mut last: Option<Serial> = None;
        let mut read_from = None;
        // The transaction being read: how many of its records so far, where the first is, and what that one follows.
        let mut open: Option<(u8, (usize, usize), Serial)> = None;
        // A seal read, until the segment it leads into is entered: where it is, and what it follows.
        let mut sealed: Option<((usize, usize), Serial)> = None;
        for (at, &(index, segment)) in there.iter().enumerate().skip(first) {
            if at > first && segment.number != there[at - 1].1.number + 1 {
                break;
            }
            if at > first {
                sealed = None;
            } else {
                history.end = (index, 0);
            }
            let mut goes_on = !self.seals;
            for (position, slot) in (if on_disk { &segment.disk } else { &segment.cache }).iter().enumerate() {
                // The first record read is taken on its own checksum. Every one after it must follow the one before.
                let Slot::Whole(record) = *slot else {
                    goes_on = false;
                    break;
                };
                if last.is_some_and(|last| record.follows != last) {
                    goes_on = false;
                    break;
                }
                history.mid_chain |= last.is_none() && record.follows != 0;
                last = Some(record.serial);
                history.epoch = history.epoch.max(record.epoch);
                history.end = (index, position + 1);
                history.head = record.serial;
                history.durable = record.durable;
                match record.kind {
                    Kind::Part => {
                        open = Some(open.map_or((1, (index, position), record.follows), |(parts, at, follows)| {
                            (parts + 1, at, follows)
                        }));
                    }
                    Kind::Commit(id) => {
                        history.crossed_segments |= read_from.is_some_and(|from| from != index);
                        read_from = Some(index);
                        history.commits.push(id);
                        history.parts.push(open.take().map_or(0, |(parts, ..)| parts));
                    }
                    Kind::Checkpoint(at) => {
                        history.checkpoints.push(at);
                        open = None;
                    }
                    Kind::Epoch => open = None,
                    Kind::Seal => {
                        goes_on = true;
                        sealed = Some(((index, position), record.follows));
                        history.end = (index + 1, 0);
                        break;
                    }
                }
            }
            if !goes_on {
                break;
            }
        }
        // Sealed into a segment that is not there: the next record goes over the seal.
        if let Some((at, follows)) = sealed {
            (history.end, history.head) = (at, follows);
        }
        // A transaction whose commit record is not there: the next record goes over its first.
        if let Some((_, at, follows)) = open {
            (history.end, history.head) = (at, follows);
            history.unfinished = true;
        }
        history
    }

    /// The journal positions whose content in the cache is not what the disk has: past the end of what the cache
    /// holds, it holds zeros.
    fn unsynced(&self) -> Vec<(usize, usize)> {
        let mut unsynced = Vec::new();
        for (segment, held) in self.segments.iter().enumerate() {
            unsynced.extend(
                (0..held.cache.len().max(held.disk.len()))
                    .filter(|&at| match held.cache.get(at) {
                        None | Some(Slot::Zero) => !zeros(held.disk.get(at)),
                        slot => held.disk.get(at) != slot,
                    })
                    .map(|at| (segment, at)),
            );
        }
        unsynced
    }

    /// What the cache holds at a position: zeros past the end of what it holds.
    fn cached(&self, (segment, at): (usize, usize)) -> Slot {
        self.segments[segment].cache.get(at).copied().unwrap_or(Slot::Zero)
    }

    fn sync_position(&mut self, (segment, at): (usize, usize)) {
        let slot = self.cached((segment, at));
        let held = &mut self.segments[segment];
        if held.disk.len() <= at {
            held.disk.resize(at + 1, Slot::Zero);
        }
        held.disk[at] = slot;
    }

    /// Put the journal's records on disk through a position: every earlier segment whole, and that one up to it.
    /// Zeros are put on disk by what syncs them ([`System::sync_zeros`]), which is what was there as a sync began.
    fn sync_through(&mut self, (segment, position): (usize, usize)) {
        for earlier in 0..segment {
            for at in 0..self.segments[earlier].cache.len() {
                if self.segments[earlier].cache[at] != Slot::Zero {
                    self.sync_position((earlier, at));
                }
            }
        }
        for at in 0..(position + 1).min(self.segments[segment].cache.len()) {
            if self.segments[segment].cache[at] != Slot::Zero {
                self.sync_position((segment, at));
            }
        }
    }

    /// The zeros in the cache that the disk does not have, by segment number and position.
    fn zeros_unsynced(&self) -> Vec<(u8, usize)> {
        self.unsynced()
            .into_iter()
            .filter(|&(segment, at)| self.cached((segment, at)) == Slot::Zero)
            .map(|(segment, at)| (self.segments[segment].number, at))
            .collect()
    }

    /// The zeros in the cache that the disk does not have, in the segments up to and through this one: what a sync
    /// through a record in it puts on disk. Zeros in a segment past it are put there by the process that wrote them,
    /// or by a sync once the tail is there.
    fn zeros_through(&self, segment: usize) -> Vec<(u8, usize)> {
        let number = self.segments[segment].number;
        self.zeros_unsynced().into_iter().filter(|&(of, _)| of <= number).collect()
    }

    /// Put these zeros on disk, those of them still in a segment there is and not written over since: a sync of
    /// the segment, which puts all that it held dirty as it began. What was written over them since is newer than
    /// the zeros, and the sync leaves it as it is.
    fn sync_zeros(&mut self, zeroed: &[(u8, usize)]) {
        for &(number, at) in zeroed {
            if let Some(held) = self.segments.iter_mut().find(|held| held.number == number)
                && at < held.disk.len()
                && zeros(held.cache.get(at))
            {
                held.disk[at] = Slot::Zero;
            }
        }
    }

    /// Put the whole journal on disk, zeros and all.
    fn sync_all(&mut self) {
        for at in self.unsynced() {
            self.sync_position(at);
        }
    }

    /// Write a slot at the tail, over whatever is there. A record written over one that is not its own may be
    /// shorter than what it is written over, and leave the end of it after: unless what was there was zeros or
    /// its own first part, what follows is not zeros.
    fn write(&mut self, slot: Slot, over_its_own: bool) {
        let (segment, position) = self.lock.tail;
        let cache = &mut self.segments[segment].cache;
        if cache.len() <= position {
            cache.resize(position + 1, Slot::Zero);
        }
        let was = std::mem::replace(&mut cache[position], slot);
        if !over_its_own && was != Slot::Zero && zeros(cache.get(position + 1)) {
            if cache.len() <= position + 1 {
                cache.push(Slot::Torn);
            } else {
                cache[position + 1] = Slot::Torn;
            }
        }
    }

    /// Append a record at the tail, chained to the head, and move both past it. `over_its_own`: the rest of a record
    /// whose first part is at the tail.
    fn append(&mut self, kind: Kind, over_its_own: bool) {
        self.serials += 1;
        let epoch = self.lock.epoch.expect("the session has started");
        let durable = if self.carries_durable { self.lock.journal_durable } else { 0 };
        let record = Record { serial: self.serials, follows: self.lock.head, epoch, durable, kind };
        self.write(Slot::Whole(record), over_its_own);
        self.lock.tail.1 += 1;
        self.lock.head = self.serials;
    }

    /// Zero the journal past a place, in the cache: the rest of its segment, and every segment after it.
    fn zero_rest(&mut self, (segment, from): (usize, usize)) {
        for (number, held) in self.segments.iter_mut().enumerate().skip(segment) {
            let from = if number == segment { from } else { 0 };
            for at in from..held.cache.len() {
                held.cache[at] = Slot::Zero;
            }
        }
    }

    /// Zero a segment from a position to the end of what it holds, in the cache, and no further.
    fn zero_in(&mut self, (segment, from): (usize, usize)) {
        if let Some(held) = self.segments.get_mut(segment) {
            for at in from..held.cache.len() {
                held.cache[at] = Slot::Zero;
            }
        }
    }

    /// Zero the journal in the cache from one place to another, through it: the rest of the first place's
    /// segment, every segment between whole, and the last up to it.
    fn zero_between(&mut self, from: (usize, usize), (segment, through): (usize, usize)) {
        if from.0 == segment {
            for at in from.1..=through {
                if let Some(slot) = self.segments[segment].cache.get_mut(at) {
                    *slot = Slot::Zero;
                }
            }
            return;
        }
        self.zero_in(from);
        for between in from.0 + 1..segment {
            self.zero_in((between, 0));
        }
        for at in 0..=through {
            if let Some(slot) = self.segments[segment].cache.get_mut(at) {
                *slot = Slot::Zero;
            }
        }
    }

    /// Whether, past a place, within `window` positions of its segment, anything is not zeros.
    fn cut_past(&self, (segment, at): (usize, usize), window: usize) -> bool {
        self.segments
            .get(segment)
            .is_some_and(|held| held.cache.iter().skip(at).take(window).any(|slot| *slot != Slot::Zero))
    }

    /// Zeros at the end of what a segment holds are what is past its end: drop them, so that a state has one form.
    fn tidy(&mut self) {
        for held in self.segments.iter_mut().chain(self.deleted.iter_mut()) {
            while held.cache.last() == Some(&Slot::Zero) {
                held.cache.pop();
            }
            while held.disk.last() == Some(&Slot::Zero) {
                held.disk.pop();
            }
        }
    }

    /// Let pages be reused up to `commit`, and delete the segments wholly before its record.
    fn trim(&mut self, commit: Id) {
        if self.within(self.lock.pin, commit) {
            self.lock.pin = commit;
        }
        if let Some((segment, _)) = self.find_commit(commit) {
            self.deleted.extend(self.segments.drain(..segment));
            self.lock.tail.0 -= segment;
            // Where a transaction under way began is after the commit's record too.
            self.lock.began.0.0 = self.lock.began.0.0.saturating_sub(segment);
        }
    }

    fn at_tail(&self) -> Option<Slot> {
        let (segment, position) = self.lock.tail;
        self.segments[segment].cache.get(position).copied()
    }

    /// The record a dead writer appended and did not publish, if the chain ends in one.
    fn orphan(&self) -> Option<Id> {
        let (segment, position) = self.lock.tail;
        match self.segments[segment].cache.get(position.checked_sub(1)?) {
            Some(Slot::Whole(Record { kind: Kind::Commit(id), .. })) if *id != self.lock.committed => Some(*id),
            _ => None,
        }
    }

    /// What the disk holds: each segment whose creation is on disk, each whose deletion is not, and the pages.
    fn on_disk(&self) -> impl PartialEq + '_ {
        let segment = |segment: &Segment| (segment.number, segment.on_disk, segment.disk.clone());
        let live: Vec<_> = self.segments.iter().map(segment).collect();
        let deleted: Vec<_> = self.deleted.iter().map(segment).collect();
        (live, deleted, self.pages_disk)
    }
}

impl Ghost {
    /// What callers are told is durable rises to what the journal is published as synced through.
    fn acknowledge(&mut self, system: &System) {
        if system.within(self.acknowledged, system.lock.journal_durable) {
            self.acknowledged = system.lock.journal_durable;
        }
    }
}

impl Database {
    /// The steps of a checkpoint after it has noted its commit, in order.
    pub fn checkpoint_steps(&self) -> Vec<CheckpointStep> {
        use CheckpointStep::{AppendFinish, AppendStart, Lock, Publish, SyncData, SyncJournal, Trim, Unlock};
        if self.protocol.data_synced_before_checkpoint_record {
            vec![SyncData, Lock, AppendStart, AppendFinish, Unlock, SyncJournal, Publish, Trim]
        } else {
            vec![Lock, AppendStart, AppendFinish, Unlock, SyncJournal, Publish, Trim, SyncData]
        }
    }

    /// Whether a checkpointer holds the writer lock: it has taken it and not yet let it go.
    fn a_checkpointer_holds_the_lock(&self, system: &System) -> bool {
        let steps = self.checkpoint_steps();
        system.checkpointers.iter().flatten().any(|(_, done)| {
            matches!(
                steps[usize::from(*done)],
                CheckpointStep::AppendStart | CheckpointStep::AppendFinish | CheckpointStep::Unlock
            )
        })
    }

    /// Do `step` of a checkpoint of `noted`. Whether the checkpoint goes on.
    fn checkpoint(&self, system: &mut System, noted: Id, step: CheckpointStep) -> bool {
        match step {
            CheckpointStep::SyncData => system.pages_disk |= system.pages,
            CheckpointStep::Lock => {
                // A checkpoint of this commit or a later one is already published: there is nothing to add.
                if system.within(noted, system.lock.checkpoint) {
                    return false;
                }
                // The append is under the word as a writer's is, since it can be torn as any can.
                system.lock.in_progress = self.protocol.in_progress_word;
                system.lock.began = (system.lock.tail, system.lock.head);
            }
            CheckpointStep::AppendStart => system.write(Slot::Torn, false),
            CheckpointStep::AppendFinish => system.append(Kind::Checkpoint(noted), true),
            CheckpointStep::Unlock => system.lock.in_progress = false,
            CheckpointStep::SyncJournal => {
                if let Some(at) = system.find(Kind::Checkpoint(noted)) {
                    system.sync_through(at);
                    let zeroed = system.zeros_through(at.0);
                    system.sync_zeros(&zeroed);
                }
                // Its record follows the commit's, so the sync covers both.
                if system.within(system.lock.journal_durable, noted) {
                    system.lock.journal_durable = noted;
                }
            }
            CheckpointStep::Publish => {
                if system.within(system.lock.checkpoint, noted) && system.lock.checkpoint != noted {
                    system.lock.previous = system.lock.checkpoint;
                    system.lock.checkpoint = noted;
                }
            }
            CheckpointStep::Trim => {
                let lock = system.lock;
                system.trim(if self.protocol.trimmed_to_previous_checkpoint { lock.previous } else { lock.checkpoint });
            }
        }
        true
    }

    /// Read the journal, take the newest checkpoint whose pages verify, and find what follows its commit. `None`
    /// if no checkpoint can be started from.
    fn reading(&self, system: &System) -> Option<Reading> {
        let history = system.history(false);
        // A checkpoint can be started from if the record of its commit was read, so that what follows it is known,
        // and its tree verifies: no writer has reused its pages, and every commit in its history has its pages in
        // the file. The empty database has no record, and its checkpoint is the journal's first.
        let usable = |checkpoint: Id| {
            let mut whole = !self.protocol.checkpoint_tree_verified || system.within(system.reused, checkpoint);
            let mut commit = checkpoint;
            while commit != 0 {
                whole &= system.pages & bit(commit) != 0;
                commit = system.born(commit).prev;
            }
            whole && (checkpoint == 0 || history.commits.contains(&checkpoint))
        };
        let mut checkpoints = history.checkpoints.clone();
        if self.protocol.checkpoints_tried_by_commit {
            checkpoints.sort_by_key(|checkpoint| std::cmp::Reverse(system.born(*checkpoint).seq.number));
        } else {
            checkpoints.reverse();
        }
        checkpoints.dedup();
        let chosen = checkpoints.iter().position(|checkpoint| usable(*checkpoint))?;
        let from = checkpoints[chosen];
        let after = history.commits.iter().position(|commit| *commit == from).map_or(0, |at| at + 1);
        // Every record that verifies is replayed: none is skipped and none is stopped at.
        let replay = history.commits[after..].iter().copied().zip(history.parts[after..].iter().copied()).collect();
        Some(Reading {
            from,
            older: checkpoints.get(chosen + 1).copied().unwrap_or(from),
            fell_back: chosen > 0,
            replay,
            history,
        })
    }

    fn recover(&self, system: &mut System, at: Recovering, step: RecoveryStep) {
        match step {
            RecoveryStep::Read => {
                let Some(reading) = self.reading(system) else {
                    system.refused = true;
                    return;
                };
                for &(id, _) in &reading.replay {
                    system.pages |= bit(id);
                }
                system.recovery = Some(Recovering {
                    read: true,
                    from: reading.from,
                    older: reading.older,
                    reached: reading.replay.last().map_or(reading.from, |(id, _)| *id),
                    end: reading.history.end,
                    head: reading.history.head,
                    epoch: reading.history.epoch,
                    fell_back: reading.fell_back,
                    durable: reading.history.durable,
                    restored: system.cut_past(reading.history.end, self.window),
                });
            }
            RecoveryStep::Open => {
                // Only what the checkpoint holds is known to be on disk; the session's first sync finds the rest.
                // Pages are reusable up to where they were before the crash. That is the checkpoint before the one
                // started from, which may be needed yet; or, after a fall back, the one started from, since the
                // run before had the checkpoint that did not verify as its newest (`staging.rs` is where giving
                // out less than before breaks).
                let reusable = if at.fell_back { at.from } else { at.older };
                // What is published as durable is the checkpoint's commit, or the durable number the last record
                // read carries if that is later: that number was published once a sync had returned, so its
                // commit is on the disk whatever has happened since.
                let carried = at.durable;
                let durable = if self.protocol.durable_from_the_last_record && system.within(at.from, carried) {
                    carried
                } else {
                    at.from
                };
                system.lock = Lock {
                    in_progress: false,
                    tail: at.end,
                    head: at.head,
                    began: (at.end, at.head),
                    committed: at.reached,
                    journal_durable: durable,
                    checkpoint: at.from,
                    previous: reusable,
                    pin: reusable,
                    epoch: None,
                    ready: false,
                };
                system.recovery = None;
                if at.restored && self.protocol.an_open_zeroes_what_it_found_cut {
                    system.zero_rest(at.end);
                }
            }
        }
    }

    /// The next thing toward starting the session, by whichever process gets there.
    fn start(&self, system: &mut System) {
        match system.lock.epoch {
            None => {
                // The newest epoch any record carries, read again by whoever starts the session.
                let newest = system.history(false).epoch;
                // What an open did not look at past where reading stopped may be what a write cut short left.
                if self.protocol.a_session_zeroes_past_its_tail_before_its_first_record {
                    system.zero_rest(system.lock.tail);
                }
                if self.protocol.epoch_per_session {
                    system.lock.epoch = Some(newest + 1);
                    system.append(Kind::Epoch, false);
                    // Without the rule, the epoch commit is appended with the record, numbered in an epoch that is
                    // not yet durable, and published.
                    if !self.protocol.numbered_once_the_epoch_is_durable {
                        let prev = system.lock.committed;
                        let seq = Seq { epoch: newest + 1, number: system.born(prev).seq.number + 1 };
                        system.commits.push(Born { seq, prev });
                        let id = system.commits.len() as Id;
                        system.append(Kind::Commit(id), false);
                        system.pages |= bit(id);
                        system.lock.committed = id;
                    }
                    system.lock.ready = !self.protocol.epoch_synced_before_first_commit;
                } else {
                    system.lock.epoch = Some(newest);
                    system.lock.ready = true;
                }
            }
            Some(_) => {
                // Through the epoch record, and the commit it publishes if that is after it (without the rule).
                let record = system.find(Kind::Epoch).expect("the session's record was appended");
                let at = system.find_commit(system.lock.committed).map_or(record, |commit| commit.max(record));
                system.sync_through(at);
                // A sync of the segment the record is in: the zeros in a later one reach the disk with its sync.
                let zeroed = system.zeros_through(at.0);
                system.sync_zeros(&zeroed);
                // Everything recovery replayed is before that record, so the sync covers it.
                if system.within(system.lock.journal_durable, system.lock.committed) {
                    system.lock.journal_durable = system.lock.committed;
                }
                system.lock.ready = true;
            }
        }
    }

    /// What the next writer does about what a dead one left.
    fn mending(&self, system: &System) -> Mending {
        let lock = system.lock;
        // Whether the dead writer's transaction got as far as its commit record.
        // A dead checkpointer's whole record is finished as well, and is left: it publishes nothing by being there.
        let committed = lock.tail.1.checked_sub(1).is_some_and(|before| {
            let last = system.segments[lock.tail.0].cache.get(before);
            matches!(last, Some(Slot::Whole(Record { kind: Kind::Commit(_) | Kind::Checkpoint(_), .. })))
        });
        if let Some(orphan) = system.orphan() {
            Mending::Replays(orphan)
        } else if self.protocol.unfinished_written_over && !committed && (lock.tail, lock.head) != lock.began {
            Mending::GoesBack
        } else if !self.protocol.unfinished_written_over && system.at_tail() == Some(Slot::Torn) {
            Mending::StepsOver
        } else {
            Mending::Clears
        }
    }

    fn mend(&self, system: &mut System) {
        match self.mending(system) {
            // A whole commit record is a commit. Its writer published no roots, so the transaction is replayed
            // through the normal write path, and the pages that writer wrote are free space nothing refers to.
            Mending::Replays(orphan) => {
                system.pages |= bit(orphan);
                system.writer = Writer::Recorded(orphan);
            }
            // It has no commit record: the tail goes back to where the transaction began, and what it wrote is zeroed.
            Mending::GoesBack => {
                (system.lock.tail, system.lock.head) = system.lock.began;
                if self.protocol.a_mend_zeroes_what_it_writes_over {
                    system.zero_rest(system.lock.tail);
                }
            }
            // Without the rule, the tail stays past what the dead writer wrote and steps over what is not whole.
            Mending::StepsOver => system.lock.tail.1 += 1,
            // A record at the tail that is not whole is zeroed with what follows it.
            Mending::Clears => {
                if self.protocol.a_mend_zeroes_what_it_writes_over && system.at_tail() == Some(Slot::Torn) {
                    system.zero_rest(system.lock.tail);
                }
                system.lock.in_progress = false;
            }
        }
    }

    /// Whether a crash now would cut a write short: what is written of a transaction with no commit record, or a
    /// record at the tail that is not whole, under the in-progress word.
    fn cut_short(&self, system: &System) -> bool {
        system.recovery.is_none()
            && system.lock.in_progress
            && (self.mending(system) == Mending::GoesBack || system.at_tail() == Some(Slot::Torn))
    }

    /// Where the furthest a writer has written is: the first part of a record at the tail, or the last record
    /// before it, which is a seal in the segment before when the tail has just moved.
    fn furthest_written(system: &System) -> (usize, usize) {
        let (segment, position) = system.lock.tail;
        if matches!(system.writer, Writer::Appending(_)) {
            return (segment, position);
        }
        if position > 0 {
            return (segment, position - 1);
        }
        let before = segment - 1;
        let head = system.lock.began.1;
        let at = system.segments[before]
            .cache
            .iter()
            .rposition(|slot| matches!(slot, Slot::Whole(record) if record.serial > head))
            .expect("the writer wrote a seal into the segment it left");
        (before, at)
    }

    fn power_loss(&self, system: &mut System, journal: u16, pages: u8, back: u8, made: u8) {
        for (bit, at) in system.unsynced().into_iter().enumerate() {
            if journal & (1 << bit) != 0 {
                system.sync_position(at);
            }
        }
        // A creation that was not synced is there or not, as a deletion is.
        let mut unmade = 0;
        system.segments.retain_mut(|segment| {
            if segment.on_disk {
                return true;
            }
            segment.on_disk = made & (1 << unmade) != 0;
            unmade += 1;
            segment.on_disk
        });
        for (bit, segment) in std::mem::take(&mut system.deleted).into_iter().enumerate() {
            if back & (1 << bit) != 0 {
                system.segments.push(segment);
            }
        }
        system.segments.sort_by_key(|segment| segment.number);
        system.pages_disk |= pages;
        // The page cache is gone: what is read from now on is what is on disk.
        for segment in &mut system.segments {
            segment.cache = segment.disk.clone();
        }
        system.pages = system.pages_disk;
        self.close(system);
    }

    /// No process is left: the lock file is not read again until recovery has rewritten it.
    fn close(&self, system: &mut System) {
        system.lock = CLOSED;
        system.writer = Writer::Idle;
        system.syncer = None;
        system.syncer_zeros = Vec::new();
        system.checkpointers = [None; 2];
        system.reader = 0;
        system.recovery = Some(Recovering {
            read: false,
            from: 0,
            older: 0,
            reached: 0,
            end: (0, 0),
            head: 0,
            epoch: 0,
            fell_back: false,
            durable: 0,
            restored: false,
        });
    }
}

const CLOSED: Lock = Lock {
    in_progress: false,
    tail: (0, 0),
    head: 0,
    began: ((0, 0), 0),
    committed: 0,
    journal_durable: 0,
    checkpoint: 0,
    previous: 0,
    pin: 0,
    epoch: None,
    ready: false,
};

impl Parted for Database {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        // The session that made the database: its epoch is the first, and the journal's first record is the
        // checkpoint of the empty database.
        let genesis = Slot::Whole(Record { serial: 1, follows: 0, epoch: 0, durable: 0, kind: Kind::Checkpoint(0) });
        let system = System {
            commits: Vec::new(),
            refused: false,
            reused: 0,
            serials: 1,
            segments: vec![Segment { number: 0, on_disk: true, cache: vec![genesis], disk: vec![genesis] }],
            deleted: Vec::new(),
            seals: self.protocol.segment_sealed_before_roll,
            newest_run: self.protocol.read_from_the_newest_run,
            carries_durable: self.protocol.durable_from_the_last_record,
            pages: 0,
            pages_disk: 0,
            lock: Lock { tail: (0, 1), head: 1, epoch: Some(0), ready: true, ..CLOSED },
            writer: Writer::Idle,
            syncer: None,
            syncer_zeros: Vec::new(),
            checkpointers: [None; 2],
            reader: 0,
            recovery: None,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if system.refused {
            return actions;
        }
        let (bounds, lock) = (&self.bounds, &system.lock);

        if spent.power_losses < bounds.power_losses {
            let journal = system.unsynced().len();
            let pages = system.pages & !system.pages_disk;
            let fresh = system.recovery.is_some_and(|at| !at.read);
            let unmade = system.segments.iter().any(|segment| !segment.on_disk);
            // A power loss with nothing unsynced, straight after one, changes nothing.
            if !fresh || journal > 0 || pages != 0 || unmade || !system.deleted.is_empty() {
                // Every subset of what is not synced: the segments deleted, the segments made, the journal
                // positions, and the commits' pages.
                let unmade = system.segments.iter().filter(|segment| !segment.on_disk).count();
                for (back, made) in (0..(1u8 << system.deleted.len()))
                    .flat_map(|back| (0..(1u8 << unmade)).map(move |made| (back, made)))
                {
                    for journal in 0..(1u16 << journal) {
                        let mut kept = pages;
                        loop {
                            actions.push(Action::PowerLoss { journal, pages: kept, back, made });
                            if kept == 0 {
                                break;
                            }
                            kept = (kept - 1) & pages;
                        }
                    }
                }
            }
        }
        if spent.die_alls < bounds.die_alls && system.recovery.is_none_or(|at| at.read) {
            actions.push(Action::AllDie);
        }
        // A session started and not yet ready has its epoch record appended and not synced, under the writer lock.
        let nothing_under_way = system.recovery.is_none()
            && system.writer == Writer::Idle
            && !lock.in_progress
            && (lock.epoch.is_none() || lock.ready)
            && system.syncer.is_none()
            && system.checkpointers.iter().all(Option::is_none);
        if spent.clean_closes < bounds.clean_closes && nothing_under_way {
            actions.push(Action::CleanClose);
        }

        if let Some(at) = system.recovery {
            // Recovery holds the recovery lock: nothing else runs until it opens.
            actions.push(Action::Recover(if at.read { RecoveryStep::Open } else { RecoveryStep::Read }));
            return actions;
        }

        let writer_lock_free =
            system.writer == Writer::Idle && !lock.in_progress && !self.a_checkpointer_holds_the_lock(system);
        if !lock.ready && writer_lock_free {
            actions.push(Action::Start);
        }
        match system.writer {
            // A checkpointer that holds the lock is waited for; one that died holding it left the word to mend.
            Writer::Idle if self.a_checkpointer_holds_the_lock(system) => {}
            Writer::Idle if lock.in_progress => actions.push(Action::Mend),
            Writer::Idle if lock.ready && spent.commits < bounds.commits => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Begun => actions.push(Action::WritePages),
            Writer::Paged(_) => {
                actions.push(Action::AppendStart);
                if spent.parts < bounds.parts {
                    actions.push(Action::AppendPart);
                }
            }
            Writer::Appending(_) => actions.push(Action::AppendFinish),
            Writer::Recorded(_) => actions.push(Action::Publish),
            Writer::Published => actions.push(Action::ClearWord),
        }
        let has_written =
            matches!(system.writer, Writer::Paged(parts) if parts > 0) || matches!(system.writer, Writer::Appending(_));
        if spent.give_ups < bounds.give_ups && has_written {
            actions.push(Action::GiveUp);
        }
        match system.syncer {
            None if lock.committed != lock.journal_durable => actions.push(Action::SyncBegin),
            None => {}
            Some(_) => actions.push(Action::SyncEnd),
        }
        for (who, checkpointer) in system.checkpointers.iter().enumerate().take(self.checkpointers) {
            match *checkpointer {
                None if lock.committed != lock.checkpoint && spent.checkpoints < bounds.checkpoints => {
                    actions.push(Action::Note(who));
                }
                None => {}
                Some((noted, done)) => {
                    let step = self.checkpoint_steps()[usize::from(done)];
                    // Its record is appended under the writer lock, in a session that has started, and once the
                    // commit it is of is durable, which is any process's sync to make so.
                    let durable = !self.protocol.checkpoint_record_of_a_durable_commit
                        || system.within(noted, lock.journal_durable);
                    if step != CheckpointStep::Lock || (writer_lock_free && lock.ready && durable) {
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
        let all_made = system.segments.iter().all(|segment| segment.on_disk);
        if spent.segments < bounds.segments && (all_made || !self.protocol.segments_made_one_at_a_time) {
            actions.push(Action::MakeSegment);
        }
        if system.segments.iter().any(|segment| !segment.on_disk) || !system.deleted.is_empty() {
            actions.push(Action::SyncDirectory);
        }
        if let Some(next) = system.segments.get(lock.tail.0 + 1) {
            let made = next.on_disk || !self.protocol.segment_durable_before_use;
            // Between two records: of different transactions, or of one that has written a record already.
            let between =
                (writer_lock_free && lock.ready) || matches!(system.writer, Writer::Paged(parts) if parts > 0);
            if made && between {
                actions.push(Action::Roll);
            }
        }
        // The gate is the lock file's durable sequence number, which is all a reader has to go by.
        let gate = !self.protocol.output_gate || system.within(lock.committed, lock.journal_durable);
        if lock.committed != system.reader && gate {
            actions.push(Action::Release);
        }
        if spent.deaths < bounds.deaths && system.writer != Writer::Idle {
            actions.push(Action::WriterDies);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let wrong = |system: &System| -> ! { unreachable!("{action:?} in {system:?}") };
        match *action {
            Action::Start => self.start(&mut system),
            Action::Begin => {
                system.lock.in_progress = self.protocol.in_progress_word;
                system.lock.began = (system.lock.tail, system.lock.head);
                system.writer = Writer::Begun;
            }
            Action::WritePages => {
                // The allocator gives out what is free as of the pin, and nothing newer.
                if system.within(system.reused, system.lock.pin) {
                    system.reused = system.lock.pin;
                }
                system.writer = Writer::Paged(0);
            }
            Action::AppendPart => {
                let Writer::Paged(parts) = system.writer else { wrong(&system) };
                system.append(Kind::Part, false);
                system.writer = Writer::Paged(parts + 1);
            }
            Action::AppendStart => {
                let Writer::Paged(parts) = system.writer else { wrong(&system) };
                system.write(Slot::Torn, false);
                system.writer = Writer::Appending(parts);
            }
            Action::AppendFinish => {
                let Writer::Appending(_) = system.writer else { wrong(&system) };
                let prev = system.lock.committed;
                let epoch = system.lock.epoch.expect("the session has started");
                let seq = Seq { epoch, number: system.born(prev).seq.number + 1 };
                system.commits.push(Born { seq, prev });
                let id = system.commits.len() as Id;
                system.append(Kind::Commit(id), true);
                // Its pages were written before it had a record.
                system.pages |= bit(id);
                system.writer = Writer::Recorded(id);
            }
            Action::Publish => {
                let Writer::Recorded(id) = system.writer else { wrong(&system) };
                system.lock.committed = id;
                system.writer = Writer::Published;
            }
            Action::ClearWord => {
                system.lock.in_progress = false;
                system.writer = Writer::Idle;
            }
            Action::GiveUp => {
                if self.protocol.a_give_up_zeroes_what_it_wrote {
                    let furthest = Self::furthest_written(&system);
                    system.zero_between(system.lock.began.0, furthest);
                }
                (system.lock.tail, system.lock.head) = system.lock.began;
                system.lock.in_progress = false;
                system.writer = Writer::Idle;
            }
            Action::CleanClose => {
                if system.lock.committed != system.lock.checkpoint {
                    system.sync_all();
                } else if self.protocol.a_close_syncs_its_zeros {
                    let zeroed = system.zeros_unsynced();
                    system.sync_zeros(&zeroed);
                }
                self.close(&mut system);
            }
            Action::Mend => self.mend(&mut system),
            Action::SyncBegin => {
                system.syncer = Some(system.lock.committed);
                system.syncer_zeros = system.zeros_unsynced();
            }
            Action::SyncEnd => {
                let noted = system.syncer.take().expect("a sync is running");
                let zeroed = std::mem::take(&mut system.syncer_zeros);
                // Everything written before the sync began is on disk. What was appended since may be or not.
                if let Some(at) = system.find_commit(noted) {
                    system.sync_through(at);
                    let number = system.segments[at.0].number;
                    let through: Vec<_> = zeroed.into_iter().filter(|&(segment, _)| segment <= number).collect();
                    system.sync_zeros(&through);
                }
                let publish = if self.protocol.sync_publishes_what_it_noted { noted } else { system.lock.committed };
                if system.within(system.lock.journal_durable, publish) {
                    system.lock.journal_durable = publish;
                }
            }
            Action::Note(who) => system.checkpointers[who] = Some((system.lock.committed, 0)),
            Action::Checkpoint(who, step) => {
                let (noted, done) = system.checkpointers[who].expect("a checkpoint is running");
                let goes_on = self.checkpoint(&mut system, noted, step);
                let last = usize::from(done) + 1 == self.checkpoint_steps().len();
                system.checkpointers[who] = if last || !goes_on { None } else { Some((noted, done + 1)) };
            }
            Action::DataSyncLies(who) => {
                let (noted, done) = system.checkpointers[who].expect("a checkpoint is running");
                system.checkpointers[who] = Some((noted, done + 1));
            }
            Action::MakeSegment => {
                let number = system.segments.last().expect("the journal has a segment").number + 1;
                system.segments.push(Segment { number, on_disk: false, cache: Vec::new(), disk: Vec::new() });
            }
            Action::SyncDirectory => {
                system.segments.iter_mut().for_each(|segment| segment.on_disk = true);
                system.deleted.clear();
            }
            Action::Roll => {
                if self.protocol.segment_sealed_before_roll {
                    system.append(Kind::Seal, false);
                }
                // The tail starts again at the head of the next segment, over whatever that segment holds.
                system.lock.tail = (system.lock.tail.0 + 1, 0);
            }
            Action::Release => system.reader = system.lock.committed,
            Action::WriterDies => system.writer = Writer::Idle,
            Action::CheckpointerDies(who) => system.checkpointers[who] = None,
            Action::AllDie => self.close(&mut system),
            Action::PowerLoss { journal, pages, back, made } => {
                self.power_loss(&mut system, journal, pages, back, made);
            }
            Action::Recover(step) => {
                let at = system.recovery.expect("recovery is running");
                self.recover(&mut system, at, step);
            }
        }
        system.tidy();
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = ghost.clone();
        match *action {
            Action::AppendFinish => {
                let Writer::Appending(parts) = before.writer else { unreachable!("{action:?} in {before:?}") };
                ghost.parts.push(parts);
            }
            Action::Publish => ghost.seen = after.lock.committed,
            Action::Mend => {
                match self.mending(before) {
                    Mending::Replays(_) => ghost.mended = true,
                    Mending::GoesBack => ghost.wrote_over_unfinished = true,
                    Mending::StepsOver | Mending::Clears => {}
                }
                match ghost.checkpointer_left.take() {
                    Some(false) => ghost.mended_a_torn_checkpoint = true,
                    Some(true) => ghost.left_a_whole_checkpoint = true,
                    None => {}
                }
            }
            Action::CheckpointerDies(who) => {
                let steps = self.checkpoint_steps();
                match before.checkpointers[who].map(|(_, done)| steps[usize::from(done)]) {
                    Some(CheckpointStep::AppendFinish) => ghost.checkpointer_left = Some(false),
                    Some(CheckpointStep::Unlock) => ghost.checkpointer_left = Some(true),
                    _ => {}
                }
            }
            // Each of these is a sync of the journal returning, with what it covers published as durable.
            Action::Start if before.lock.epoch.is_some() => {
                ghost.unsynced_since_recovery = false;
                ghost.acknowledge(after);
            }
            // Without the rule, an epoch commit appended with the record: no records before it, and published.
            Action::Start if after.commits.len() > before.commits.len() => {
                ghost.parts.push(0);
                ghost.seen = after.lock.committed;
            }

            Action::SyncEnd | Action::Checkpoint(_, CheckpointStep::SyncJournal) => {
                ghost.unsynced_since_recovery = false;
                ghost.acknowledge(after);
            }
            Action::Roll => ghost.crossed_a_seal |= matches!(before.writer, Writer::Paged(_)),
            Action::Release => {
                ghost.released = before.lock.committed;
                let lock = &before.lock;
                ghost.released_past_the_checkpoint_before_a_sync |= ghost.unsynced_since_recovery
                    && lock.committed != lock.checkpoint
                    && before.within(lock.checkpoint, lock.committed);
            }
            Action::AllDie => {
                ghost.found = Found::default();
                if before.recovery.is_none() {
                    let cut = self.cut_short(before);
                    ghost.cut |= cut;
                    ghost.cut_as_all_died = cut;
                }
            }
            Action::CleanClose => ghost.closed_clean = true,
            Action::PowerLoss { journal, back, made, .. } => {
                // What was written and is not on disk is cut short by the power; zeros not on disk are lost with it.
                ghost.cut |= self.cut_short(before);
                ghost.cut_as_all_died = false;
                for (bit, (segment, at)) in before.unsynced().into_iter().enumerate() {
                    if journal & (1 << bit) == 0 {
                        match before.cached((segment, at)) {
                            Slot::Zero => ghost.zeros_lost = true,
                            _ => ghost.cut = true,
                        }
                    }
                }
                // A segment whose creation was not on disk and is gone takes what was written into it.
                for (unmade, held) in before.segments.iter().filter(|held| !held.on_disk).enumerate() {
                    if made & (1 << unmade) == 0 && held.cache.iter().any(|slot| *slot != Slot::Zero) {
                        ghost.cut = true;
                    }
                }
                let steps = self.checkpoint_steps();
                ghost.power_lost_mid_checkpoint_record |= before
                    .checkpointers
                    .iter()
                    .flatten()
                    .any(|(_, done)| steps[usize::from(*done)] == CheckpointStep::AppendFinish);
                ghost.came_back |= back != 0;
                ghost.stayed |= made != 0;
                ghost.seen = 0;
                ghost.found = Found::default();
            }
            Action::Recover(RecoveryStep::Read) => {
                if let Some(reading) = self.reading(before) {
                    let wrote = |id: Id| ghost.parts[usize::from(id) - 1];
                    // A transaction is replayed from all its records or not at all.
                    let corrupt = reading.replay.iter().any(|&(id, read)| read != wrote(id));
                    let replayed_parts = reading.replay.iter().any(|&(id, _)| wrote(id) > 0);
                    ghost.corrupt |= corrupt;
                    ghost.started_from_a_reused_tree |= !before.within(before.reused, reading.from);
                    let unpublished = |id: Id| id != 0 && ghost.published & bit(id) == 0;
                    ghost.recovered_by_an_unpublished_checkpoint |=
                        unpublished(reading.older) || (reading.fell_back && unpublished(reading.from));
                    ghost.found = Found {
                        replayed: !reading.replay.is_empty(),
                        crossed_segments: reading.history.crossed_segments,
                        mid_chain: reading.history.mid_chain,
                        unfinished: reading.history.unfinished,
                        replayed_parts,
                    };
                }
            }
            Action::Checkpoint(_, CheckpointStep::Publish) => ghost.published |= bit(after.lock.checkpoint),
            Action::Recover(RecoveryStep::Open) => {
                (ghost.cut, ghost.cut_as_all_died, ghost.zeros_lost, ghost.closed_clean) = (false, false, false, false);
                ghost.unsynced_since_recovery = true;
                ghost.seen = after.lock.committed;
                ghost.found = Found::default();
            }
            Action::Start
            | Action::Begin
            | Action::WritePages
            | Action::AppendPart
            | Action::AppendStart
            | Action::ClearWord
            | Action::SyncBegin
            | Action::Note(_)
            | Action::Checkpoint(..)
            | Action::DataSyncLies(_)
            | Action::MakeSegment
            | Action::SyncDirectory
            | Action::GiveUp
            | Action::WriterDies => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Begin => spent.commits += 1,
            Action::AppendPart => spent.parts += 1,
            Action::Note(_) => spent.checkpoints += 1,
            Action::DataSyncLies(_) => spent.lying_syncs += 1,
            Action::MakeSegment => spent.segments += 1,
            Action::WriterDies | Action::CheckpointerDies(_) => spent.deaths += 1,
            Action::AllDie => spent.die_alls += 1,
            Action::GiveUp => spent.give_ups += 1,
            Action::CleanClose => spent.clean_closes += 1,
            Action::PowerLoss { .. } => spent.power_losses += 1,
            _ => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::RecoveryStep::{Open, Read};
    use super::{Action, Kind, Record, RecoveryStep, Slot, State, Writer};

    /// The database is open, with no process mid-step: the only states that may have nothing left to do.
    pub fn at_rest(state: &State) -> bool {
        state.system.recovery.is_none()
            && state.system.writer == Writer::Idle
            && !state.system.lock.in_progress
            && state.system.lock.ready
            && state.system.syncer.is_none()
            && state.system.checkpointers.iter().all(Option::is_none)
    }

    /// Recovery never refuses the files a crash left.
    pub fn every_crash_opens(state: &State) -> bool {
        !state.system.refused
    }

    /// What recovery opens is made of whole transactions: none is replayed from some of its records.
    pub fn what_opens_is_whole_transactions(state: &State) -> bool {
        !state.ghost.corrupt
    }

    /// No two commits were ever given the same sequence number.
    pub fn no_sequence_number_is_issued_twice(state: &State) -> bool {
        let seqs = &state.system.commits;
        seqs.iter().enumerate().all(|(at, born)| seqs[..at].iter().all(|earlier| earlier.seq != born.seq))
    }

    /// Every commit acknowledged durable is in the journal as the disk has it, or in a checkpoint the disk has.
    pub fn what_is_acknowledged_is_on_disk(state: &State) -> bool {
        state.system.recovery.is_some() || on_disk(state, state.ghost.acknowledged)
    }

    /// And so is the commit the lock file has as durable, which is what a reader's output gate goes by.
    pub fn what_is_published_durable_is_on_disk(state: &State) -> bool {
        state.system.recovery.is_some() || on_disk(state, state.system.lock.journal_durable)
    }

    fn on_disk(state: &State, commit: u8) -> bool {
        let disk = state.system.history(true);
        disk.commits.contains(&commit)
            || disk.checkpoints.iter().any(|checkpoint| state.system.within(commit, *checkpoint))
    }

    fn opens_holding(action: &Action, after: &State, commit: u8) -> bool {
        *action != Action::Recover(RecoveryStep::Open) || after.system.within(commit, after.system.lock.committed)
    }

    /// What recovery opens holds every commit acknowledged durable.
    pub fn no_acknowledged_commit_is_lost(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.ghost.acknowledged)
    }

    /// What recovery opens holds everything a reader released.
    pub fn nothing_released_is_lost(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.ghost.released)
    }

    /// With the power still on, what recovery opens holds every commit a reader could have seen.
    pub fn only_a_power_loss_loses_a_commit(before: &State, action: &Action, after: &State) -> bool {
        opens_holding(action, after, before.ghost.seen)
    }

    /// While a process lives, the published commit only moves forward.
    pub fn a_published_commit_is_not_taken_back(before: &State, _: &Action, after: &State) -> bool {
        before.system.recovery.is_some()
            || after.system.recovery.is_some()
            || after.system.within(before.system.lock.committed, after.system.lock.committed)
    }

    /// An open puts nothing on disk and changes nothing in the journal, but to zero in the cache what a write it
    /// found cut short left past where reading stopped; and where it has nothing to replay it writes no page either.
    pub fn an_open_syncs_nothing(before: &State, action: &Action, after: &State) -> bool {
        let Action::Recover(_) = action else { return true };
        let replayed = before.ghost.found.replayed || after.ghost.found.replayed;
        let mut zeroed = before.system.clone();
        if let Some(at) = before.system.recovery.filter(|at| at.restored && *action == Action::Recover(Open)) {
            zeroed.zero_rest(at.end);
            zeroed.tidy();
        }
        before.system.on_disk() == after.system.on_disk()
            && (before.system.segments == after.system.segments || zeroed.segments == after.system.segments)
            && (replayed || before.system.pages == after.system.pages)
    }

    fn says_it_restored(action: &Action, after: &State) -> bool {
        *action == Action::Recover(Read) && after.system.recovery.is_some_and(|at| at.restored)
    }

    /// An open after the last process closed with nothing under way says it restored nothing, whatever came
    /// before the close, and whether or not the power went after it.
    pub fn an_open_after_a_clean_close_says_nothing(before: &State, action: &Action, after: &State) -> bool {
        !(before.ghost.closed_clean && says_it_restored(action, after))
    }

    /// An open says it restored only when a crash since the last open cut a write short, or the power took zeros
    /// that were not yet on disk and brought back what they were written over.
    pub fn an_open_says_it_restored_only_what_a_crash_cut(before: &State, action: &Action, after: &State) -> bool {
        !says_it_restored(action, after) || before.ghost.cut || before.ghost.zeros_lost
    }

    /// An open after every process died, cutting a write short, says it restored.
    pub fn a_write_cut_short_as_every_process_died_is_said(before: &State, action: &Action, after: &State) -> bool {
        *action != Action::Recover(Read)
            || after.system.recovery.is_none()
            || !before.ghost.cut_as_all_died
            || says_it_restored(action, after)
    }

    fn read_and_restored(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| at.read && at.restored)
    }

    /// An open has read the journal and says it restored what every process dying cut.
    pub fn an_open_says_it_restored_what_every_process_dying_cut(state: &State) -> bool {
        read_and_restored(state) && state.ghost.cut_as_all_died
    }

    /// An open has read the journal and says it restored what the power cut.
    pub fn an_open_says_it_restored_what_the_power_cut(state: &State) -> bool {
        read_and_restored(state) && state.ghost.cut && !state.ghost.cut_as_all_died
    }

    /// An open has read the journal after the last process closed with nothing under way.
    pub fn an_open_comes_after_a_clean_close(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| at.read) && state.ghost.closed_clean
    }

    /// A writer gave up part-way.
    pub fn a_writer_gives_up(state: &State) -> bool {
        state.spent.give_ups > 0
    }

    /// The power took zeros that were not on disk.
    pub fn the_power_takes_zeros(state: &State) -> bool {
        state.ghost.zeros_lost
    }

    /// A writer died at each step of a commit, each left for the next writer to find.
    pub mod a_writer_died {
        use super::super::{Slot, State, Writer};

        fn left(state: &State) -> bool {
            state.system.recovery.is_none() && state.system.writer == Writer::Idle && state.system.lock.in_progress
        }

        /// Before any of its record: with or without its pages written, which leave no trace.
        pub fn before_its_record(state: &State) -> bool {
            left(state) && state.system.orphan().is_none() && state.system.at_tail() != Some(Slot::Torn)
        }

        /// With part of its record written.
        pub fn mid_record(state: &State) -> bool {
            left(state) && state.system.at_tail() == Some(Slot::Torn)
        }

        /// With its record whole and nothing published.
        pub fn before_publishing(state: &State) -> bool {
            left(state) && state.system.orphan().is_some()
        }
    }

    /// Recovery starts from a tree whose pages no writer has reused.
    pub fn recovery_starts_from_a_whole_tree(state: &State) -> bool {
        !state.ghost.started_from_a_reused_tree
    }

    /// The next holder of the writer lock wrote over the torn record of a checkpointer that died appending it.
    pub fn a_dead_checkpointers_torn_record_is_written_over(state: &State) -> bool {
        state.ghost.mended_a_torn_checkpoint
    }

    /// The next holder of the writer lock left the whole record of a checkpointer that died before letting go.
    pub fn a_dead_checkpointers_whole_record_is_left(state: &State) -> bool {
        state.ghost.left_a_whole_checkpoint
    }

    /// The power went while a checkpointer had part of its record in the journal.
    pub fn the_power_goes_mid_checkpoint_record(state: &State) -> bool {
        state.ghost.power_lost_mid_checkpoint_record
    }

    /// A recovery published as durable a commit after the checkpoint it started from, by the number the last
    /// record carried, and a reader let out what it read there with no sync since.
    pub fn a_reader_releases_past_the_checkpoint_before_the_first_sync(state: &State) -> bool {
        state.ghost.released_past_the_checkpoint_before_a_sync
    }

    /// Recovery replayed a transaction of more than one record.
    pub fn a_transaction_of_several_records_is_replayed(state: &State) -> bool {
        state.ghost.found.replayed_parts
    }

    /// A transaction went on into the next segment between two of its records.
    pub fn a_transaction_crosses_a_seal(state: &State) -> bool {
        state.ghost.crossed_a_seal && state.ghost.found.replayed_parts
    }

    /// A writer died part-way through a transaction, and the next writer went back over what it wrote.
    pub fn a_dead_writers_unfinished_transaction_is_written_over(state: &State) -> bool {
        state.ghost.wrote_over_unfinished
    }

    /// Recovery read a transaction with no commit record, and the session's first record went over it.
    pub fn recovery_finds_an_unfinished_transaction(state: &State) -> bool {
        state.ghost.found.unfinished
    }

    /// A writer replayed a dead writer's record and published it.
    pub fn a_dead_writers_record_is_replayed(state: &State) -> bool {
        state.ghost.mended && state.system.recovery.is_none() && !state.system.lock.in_progress
    }

    /// Recovery started from the checkpoint before the newest, because the newest did not verify.
    pub fn recovery_falls_back(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| at.fell_back)
    }

    /// Recovery started from a checkpoint that was not the empty database and replayed past it.
    pub fn recovery_replays_after_a_checkpoint(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| at.read && at.from != 0) && state.ghost.found.replayed
    }

    /// Recovery found a checkpoint of the newest commit and had nothing to replay: what a clean close leaves.
    pub fn recovery_finds_nothing_to_do(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| at.read && at.from != 0) && !state.ghost.found.replayed
    }

    /// Recovery started from a checkpoint whose record it read from the page cache: the disk does not have it.
    pub fn recovery_takes_a_checkpoint_whose_record_is_not_on_disk(state: &State) -> bool {
        state
            .system
            .recovery
            .is_some_and(|at| at.read && at.from != 0 && !state.system.history(true).checkpoints.contains(&at.from))
    }

    /// Recovery read commits from more than one segment.
    pub fn recovery_reads_across_segments(state: &State) -> bool {
        state.ghost.found.crossed_segments
    }

    /// Recovery started reading at a record whose predecessor was in a segment since deleted.
    pub fn recovery_starts_mid_chain(state: &State) -> bool {
        state.ghost.found.mid_chain
    }

    /// A deleted segment came back after a power loss, and the database opened.
    pub fn a_deleted_segment_comes_back(state: &State) -> bool {
        state.ghost.came_back && state.system.recovery.is_none()
    }

    /// A segment whose creation was not synced was still there after a power loss, and the database opened.
    pub fn an_unsynced_segment_stays(state: &State) -> bool {
        state.ghost.stayed && state.system.recovery.is_none()
    }

    /// Two checkpoints are under way at once.
    pub fn two_checkpoints_overlap(state: &State) -> bool {
        state.system.checkpointers.iter().all(Option::is_some)
    }

    /// The journal has a checkpoint record after one whose commit is later: the order records lie in is not the
    /// order of the checkpoints they are of.
    pub fn a_checkpoint_record_lies_after_a_newer_one(state: &State) -> bool {
        let mut newest: Option<u8> = None;
        for segment in &state.system.segments {
            for slot in &segment.cache {
                if let Slot::Whole(Record { kind: Kind::Checkpoint(id), .. }) = slot {
                    let number = state.system.born(*id).seq.number;
                    if newest.is_some_and(|newest| number < newest) {
                        return true;
                    }
                    newest = newest.max(Some(number));
                }
            }
        }
        false
    }

    /// The journal holds a whole checkpoint record whose pages have been reused: one recovery must not start from,
    /// and is kept from only by checking that a checkpoint's pages are there.
    pub fn a_checkpoint_record_lies_whose_pages_were_reused(state: &State) -> bool {
        let system = &state.system;
        system.segments.iter().flat_map(|segment| &segment.cache).any(|slot| {
            matches!(slot, Slot::Whole(Record { kind: Kind::Checkpoint(id), .. }) if !system.within(system.reused, *id))
        })
    }

    /// A recovery started from, or kept as the one before, a checkpoint whose record no checkpointer published.
    pub fn a_recovery_leans_on_an_unpublished_checkpoint(state: &State) -> bool {
        state.ghost.recovered_by_an_unpublished_checkpoint
    }

    /// A commit that was published is gone after a power loss, and the database is open again.
    pub fn a_power_loss_loses_a_commit(state: &State) -> bool {
        state.system.recovery.is_none()
            && state.spent.power_losses > 0
            && (1..=state.system.commits.len() as u8).any(|id| !state.system.within(id, state.system.lock.committed))
    }

    /// A whole commit record lies at or past the tail of an open database: one the chain no longer reaches, not yet
    /// zeroed or written over. A session's first write zeros it, so it is there between an open and that write.
    pub fn a_dead_record_lies_past_the_tail(state: &State) -> bool {
        let (tail, end) = state.system.lock.tail;
        state.system.recovery.is_none()
            && state.system.segments.iter().enumerate().skip(tail).any(|(segment, held)| {
                let from = if segment == tail { end } else { 0 };
                held.cache
                    .iter()
                    .skip(from)
                    .any(|slot| matches!(slot, Slot::Whole(Record { kind: Kind::Commit(_), .. })))
            })
    }

    /// Recovery was itself cut short and ran again.
    pub fn recovery_is_cut_short(state: &State) -> bool {
        state.system.recovery.is_some_and(|at| !at.read) && state.spent.power_losses + state.spent.die_alls >= 2
    }

    /// A commit made in a later session than the first.
    pub fn a_commit_follows_a_recovery(state: &State) -> bool {
        state.system.commits.iter().any(|born| born.seq.epoch > 0)
    }

    /// A session was opened and read from before anything was written to start it.
    pub fn a_session_is_open_and_not_started(state: &State) -> bool {
        state.system.recovery.is_none() && state.system.lock.epoch.is_none()
    }

    /// A segment has been deleted.
    pub fn a_segment_is_deleted(state: &State) -> bool {
        state.system.recovery.is_none() && state.system.segments[0].number > 0
    }

    /// Pages have become reusable past the empty database.
    pub fn pages_become_reusable(state: &State) -> bool {
        state.system.reused != 0
    }

    /// A reader released a commit.
    pub fn a_reader_releases(state: &State) -> bool {
        state.ghost.released != 0
    }
}

#[cfg(test)]
mod tests {
    use super::holds::{self, a_writer_died};
    use super::{ALL, Action, Bounds, Database, Protocol, State};
    use crate::explore::{Check, Finding, Report};

    const NONE: Bounds = Bounds {
        commits: 0,
        checkpoints: 0,
        deaths: 0,
        die_alls: 0,
        power_losses: 0,
        lying_syncs: 0,
        segments: 0,
        parts: 0,
        give_ups: 0,
        clean_closes: 0,
    };

    /// The most states a run here visits.
    const LIMIT: usize = 16_000_000;

    type OfState = fn(&State) -> bool;
    type OfStep = fn(&State, &Action, &State) -> bool;

    /// What is true of every state, each with its name, written here and nowhere else.
    const ALWAYS: [(&str, OfState); 6] = [
        ("recovery starts from a whole tree", holds::recovery_starts_from_a_whole_tree),
        ("every crash opens", holds::every_crash_opens),
        ("what opens is whole transactions", holds::what_opens_is_whole_transactions),
        ("no sequence number is issued twice", holds::no_sequence_number_is_issued_twice),
        ("what is acknowledged durable is on disk", holds::what_is_acknowledged_is_on_disk),
        ("what is published as durable is on disk", holds::what_is_published_durable_is_on_disk),
    ];

    /// And of every move.
    const STEPS: [(&str, OfStep); 8] = [
        ("no acknowledged commit is lost", holds::no_acknowledged_commit_is_lost),
        ("nothing released is lost", holds::nothing_released_is_lost),
        ("only a power loss loses a commit", holds::only_a_power_loss_loses_a_commit),
        ("a published commit is not taken back", holds::a_published_commit_is_not_taken_back),
        ("an open syncs nothing", holds::an_open_syncs_nothing),
        ("an open after a clean close says nothing", holds::an_open_after_a_clean_close_says_nothing),
        ("an open says it restored only what a crash cut", holds::an_open_says_it_restored_only_what_a_crash_cut),
        ("a write cut short as every process died is said", holds::a_write_cut_short_as_every_process_died_is_said),
    ];

    /// Everything the claims say, of one database.
    fn check(database: &Database) -> Check<'_, Database> {
        let check = Check::new(database).may_end(holds::at_rest).limit(LIMIT);
        let check = ALWAYS.into_iter().fold(check, |check, (property, holds)| check.always(property, holds));
        STEPS.into_iter().fold(check, |check, (property, holds)| check.step(property, holds))
    }

    fn design(bounds: Bounds) -> Database {
        Database { protocol: Protocol::DESIGN, bounds, checkpointers: 1, window: 1 }
    }

    /// The design, but recovery publishes the checkpoint's commit as durable and no record carries the durable
    /// number. The runs that are about something else take it, since what records carry makes the largest runs
    /// three times as large, 9.3 million states and 5.1 GB. Each of them is also run with the design whole, marked
    /// `#[ignore]` with its states and memory, by the nightly's long job: what records carry is where it meets the
    /// rules those runs are about. The runs of deaths, power losses and every process dying take the design whole
    /// on every push.
    fn carrying_nothing(database: Database) -> Database {
        Database { protocol: Protocol { durable_from_the_last_record: false, ..database.protocol }, ..database }
    }

    /// The design whole, for a run of the nightly's long job, or carrying nothing, for every push.
    fn whole_or_not(whole: bool, database: Database) -> Database {
        if whole { database } else { carrying_nothing(database) }
    }

    /// The run held, and how much it visited is said where `--nocapture` shows it.
    fn held(name: &str, report: Report<Database>) {
        report.assert_holds();
        eprintln!("journal: {name}: {} states, depth {}", report.states, report.depth);
    }

    fn rests_or_refuses(state: &State) -> bool {
        holds::at_rest(state) || !holds::every_crash_opens(state)
    }

    /// One property alone, by its name, so that a run without a rule says which claim that rule holds up. What
    /// the run broke, which is that name if it broke the property.
    fn alone(database: &Database, property: &str) -> String {
        let check = Check::new(database).may_end(rests_or_refuses).limit(LIMIT);
        let always = ALWAYS.into_iter().find(|(name, _)| *name == property);
        let step = STEPS.into_iter().find(|(name, _)| *name == property);
        broken(match (always, step) {
            (Some((name, holds)), _) => check.always(name, holds).run(),
            (None, Some((name, holds))) => check.step(name, holds).run(),
            (None, None) => panic!("no property is called {property}"),
        })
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

    /// The design without a rule, and carrying nothing (`carrying_nothing`), unless the rule asks for it.
    fn without(rule: fn(&mut Protocol), bounds: Bounds) -> Database {
        let mut protocol = Protocol { durable_from_the_last_record: false, ..Protocol::DESIGN };
        rule(&mut protocol);
        Database { protocol, bounds, checkpointers: 1, window: 1 }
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
            .sometimes("a dead writer's record is replayed", holds::a_dead_writers_record_is_replayed)
            .sometimes(
                "a dead checkpointer's torn record is written over",
                holds::a_dead_checkpointers_torn_record_is_written_over,
            )
            .sometimes("a dead checkpointer's whole record is left", holds::a_dead_checkpointers_whole_record_is_left)
            .sometimes("recovery replays after a checkpoint", holds::recovery_replays_after_a_checkpoint)
            .sometimes("recovery finds nothing to do", holds::recovery_finds_nothing_to_do)
            .sometimes("a session is open and not started", holds::a_session_is_open_and_not_started)
            .sometimes("pages become reusable", holds::pages_become_reusable)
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
            .sometimes("the power goes mid-checkpoint-record", holds::the_power_goes_mid_checkpoint_record)
            .sometimes(
                "a reader releases past the checkpoint before the first sync",
                holds::a_reader_releases_past_the_checkpoint_before_the_first_sync,
            )
            .sometimes("pages become reusable", holds::pages_become_reusable)
            .sometimes("a dead record lies past the tail", holds::a_dead_record_lies_past_the_tail)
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
            .sometimes("a dead record lies past the tail", holds::a_dead_record_lies_past_the_tail)
            .run();
        held("two power losses", report);
    }

    // holds: commit.durable-prefix
    // holds: checkpoint.stalled-blocks-none
    #[test]
    fn two_checkpointers_need_no_protocol_between_them() {
        two_checkpointers_need_no_protocol_between_them_run(false);
    }

    /// The same, with the design whole: records carry the durable number and recovery publishes it.
    #[test]
    #[ignore = "6.3 million states, 3.5 GB: the nightly's long job runs it"]
    fn two_checkpointers_need_no_protocol_between_them_with_the_design_whole() {
        two_checkpointers_need_no_protocol_between_them_run(true);
    }

    fn two_checkpointers_need_no_protocol_between_them_run(full: bool) {
        let bounds = Bounds { commits: 3, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE };
        let database = whole_or_not(full, Database { checkpointers: 2, ..design(bounds) });
        let report = check(&database)
            .sometimes("two checkpoints overlap", holds::two_checkpoints_overlap)
            .sometimes("a checkpoint record lies after a newer one", holds::a_checkpoint_record_lies_after_a_newer_one)
            .sometimes(
                "a recovery leans on an unpublished checkpoint",
                holds::a_recovery_leans_on_an_unpublished_checkpoint,
            )
            .sometimes(
                "a checkpoint record lies whose pages were reused",
                holds::a_checkpoint_record_lies_whose_pages_were_reused,
            )
            .sometimes("pages become reusable", holds::pages_become_reusable)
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
            .sometimes("a dead record lies past the tail", holds::a_dead_record_lies_past_the_tail)
            .run();
        held("two segments", report);
    }

    /// Segments are deleted, and a deletion that did not reach the disk leaves one behind. Whichever come back, the
    /// database opens to a durable prefix, reading from the middle of the chain.
    // holds: commit.durable-prefix
    #[test]
    fn a_deleted_segment_that_comes_back_changes_nothing() {
        let bounds = Bounds { commits: 2, checkpoints: 2, power_losses: 1, segments: 2, ..NONE };
        let report = check(&design(bounds))
            .sometimes("a segment is deleted", holds::a_segment_is_deleted)
            .sometimes("a deleted segment comes back", holds::a_deleted_segment_comes_back)
            .sometimes("an unsynced segment stays", holds::an_unsynced_segment_stays)
            .sometimes("recovery starts mid-chain", holds::recovery_starts_mid_chain)
            .sometimes("recovery reads across segments", holds::recovery_reads_across_segments)
            .run();
        held("deleted segments", report);
    }

    /// No commit is too large: a transaction is as many chained records as it needs, the last of them its commit,
    /// and the journal can leave a segment between any two.
    // holds: commit.durable-prefix
    // holds: commit.unfinished-never-replayed
    #[test]
    fn a_transaction_of_several_records_is_replayed_whole_or_not_at_all() {
        a_transaction_of_several_records_is_replayed_whole_or_not_at_all_run(false);
    }

    /// The same, with the design whole: records carry the durable number and recovery publishes it.
    #[test]
    #[ignore = "4.2 million states, 2.6 GB: the nightly's long job runs it"]
    fn a_transaction_of_several_records_is_replayed_whole_or_not_at_all_with_the_design_whole() {
        a_transaction_of_several_records_is_replayed_whole_or_not_at_all_run(true);
    }

    fn a_transaction_of_several_records_is_replayed_whole_or_not_at_all_run(full: bool) {
        let bounds = Bounds { commits: 2, parts: 2, deaths: 1, die_alls: 1, power_losses: 1, segments: 1, ..NONE };
        let report = check(&whole_or_not(full, design(bounds)))
            .sometimes(
                "a transaction of several records is replayed",
                holds::a_transaction_of_several_records_is_replayed,
            )
            .sometimes("a transaction crosses a seal", holds::a_transaction_crosses_a_seal)
            .sometimes(
                "a dead writer's unfinished transaction is written over",
                holds::a_dead_writers_unfinished_transaction_is_written_over,
            )
            .sometimes("recovery finds an unfinished transaction", holds::recovery_finds_an_unfinished_transaction)
            .run();
        held("transactions of several records", report);
    }

    #[test]
    fn a_tail_left_past_an_unfinished_transaction_joins_its_records_to_the_next_commit() {
        let bounds = Bounds { commits: 2, parts: 1, deaths: 1, die_alls: 1, ..NONE };
        let database = without(|rules| rules.unfinished_written_over = false, bounds);
        let property = "what opens is whole transactions";
        assert_eq!(alone(&database, property), property);
    }

    /// Two checkpoints are under way when every process dies, so both their records may be in the page cache and
    /// neither on disk when recovery reads them. Then the power goes.
    // holds: commit.durable-prefix
    // holds: commit.durable-after-sync
    #[test]
    fn two_checkpoints_cut_short_by_every_process_dying_publish_nothing_that_is_not_on_disk() {
        two_checkpoints_cut_short_by_every_process_dying_publish_nothing_that_is_not_on_disk_run(false);
    }

    /// The same, with the design whole: records carry the durable number and recovery publishes it.
    #[test]
    #[ignore = "9.3 million states, 5.3 GB: the nightly's long job runs it"]
    fn two_checkpoints_cut_short_by_every_process_dying_publish_nothing_that_is_not_on_disk_with_the_design_whole() {
        two_checkpoints_cut_short_by_every_process_dying_publish_nothing_that_is_not_on_disk_run(true);
    }

    fn two_checkpoints_cut_short_by_every_process_dying_publish_nothing_that_is_not_on_disk_run(full: bool) {
        let bounds = Bounds { commits: 3, checkpoints: 2, die_alls: 1, power_losses: 1, ..NONE };
        let database = whole_or_not(full, Database { checkpointers: 2, ..design(bounds) });
        let report = check(&database)
            .sometimes("two checkpoints overlap", holds::two_checkpoints_overlap)
            .sometimes(
                "recovery takes a checkpoint whose record is not on disk",
                holds::recovery_takes_a_checkpoint_whose_record_is_not_on_disk,
            )
            .sometimes("a power loss loses a commit", holds::a_power_loss_loses_a_commit)
            .run();
        held("two checkpointers, every process dying, then the power", report);
    }

    // holds: open.syncs-nothing
    // holds: commit.durable-after-sync
    #[test]
    fn an_open_after_every_process_died_reads_the_page_cache_and_loses_nothing() {
        let bounds = Bounds { commits: 2, checkpoints: 2, die_alls: 1, power_losses: 1, ..NONE };
        let report = check(&design(bounds))
            .sometimes("recovery finds nothing to do", holds::recovery_finds_nothing_to_do)
            .sometimes("a session is open and not started", holds::a_session_is_open_and_not_started)
            .sometimes(
                "recovery takes a checkpoint whose record is not on disk",
                holds::recovery_takes_a_checkpoint_whose_record_is_not_on_disk,
            )
            .sometimes("a reader releases", holds::a_reader_releases)
            .run();
        held("every process dying, then the power", report);
    }

    /// A sync of the data file that lies, once: the checkpoint recorded after it does not verify, and recovery
    /// starts from the one before. Nothing acknowledged is lost, because no commit's durability rests on the data
    /// file.
    // holds: commit.durable-prefix
    #[test]
    fn a_sync_of_the_data_file_that_lies_costs_a_longer_replay() {
        a_sync_of_the_data_file_that_lies_costs_a_longer_replay_run(false);
    }

    /// The same, with the design whole: records carry the durable number and recovery publishes it.
    #[test]
    #[ignore = "9.3 million states, 5.1 GB: the nightly's long job runs it"]
    fn a_sync_of_the_data_file_that_lies_costs_a_longer_replay_with_the_design_whole() {
        a_sync_of_the_data_file_that_lies_costs_a_longer_replay_run(true);
    }

    fn a_sync_of_the_data_file_that_lies_costs_a_longer_replay_run(full: bool) {
        let bounds = Bounds { commits: 3, checkpoints: 3, deaths: 1, power_losses: 1, lying_syncs: 1, ..NONE };
        let report = check(&whole_or_not(full, design(bounds)))
            .sometimes("recovery falls back", holds::recovery_falls_back)
            .run();
        held("a lying sync of the data file", report);
    }

    #[test]
    fn a_lying_sync_loses_the_database_if_pages_were_reusable_up_to_the_newest_checkpoint() {
        let bounds = Bounds { commits: 3, checkpoints: 2, power_losses: 1, lying_syncs: 1, ..NONE };
        let database = without(|rules| rules.trimmed_to_previous_checkpoint = false, bounds);
        assert_eq!(alone(&database, "every crash opens"), "every crash opens");
    }

    #[test]
    fn trimming_to_the_newest_checkpoint_is_safe_while_every_sync_is_honest() {
        let bounds = Bounds { commits: 3, checkpoints: 2, deaths: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.trimmed_to_previous_checkpoint = false, bounds);
        held("trimmed to the newest", check(&database).run());
    }

    /// The previous checkpoint covers one that does not verify. It does not cover a protocol that records every
    /// checkpoint before its sync: the next checkpoint lets pages go that the one before still needed.
    #[test]
    fn a_checkpoint_recorded_before_its_sync_every_time_is_refused() {
        let bounds = Bounds { commits: 3, checkpoints: 3, deaths: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.data_synced_before_checkpoint_record = false, bounds);
        assert_eq!(alone(&database, "every crash opens"), "every crash opens");
    }

    /// Every process dies with the machine up, and recovery reads the journal from the page cache. A checkpoint
    /// record there was appended and never synced, and neither was its commit's. Recovery publishes that commit as
    /// durable; a reader releases what it read; the power goes, and the commit with it.
    #[test]
    fn a_checkpoint_record_of_a_commit_not_yet_durable_has_recovery_publish_what_is_not_on_disk() {
        let bounds = Bounds { commits: 1, checkpoints: 1, die_alls: 1, power_losses: 1, ..NONE };
        let database = without(|rules| rules.checkpoint_record_of_a_durable_commit = false, bounds);
        let property = "what is published as durable is on disk";
        assert_eq!(alone(&database, property), property);
        let property = "nothing released is lost";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn a_reader_that_starts_at_the_lowest_segment_is_led_astray_by_one_that_came_back() {
        let bounds = Bounds { commits: 2, checkpoints: 2, power_losses: 1, segments: 2, ..NONE };
        let database = without(|rules| rules.read_from_the_newest_run = false, bounds);
        let report = check(&database).run();
        assert!(matches!(report.finding, Finding::Broken { .. }), "{report}");
        broken(report);
    }

    /// A creation that is not synced is there or not after a power loss. Two made at once can leave the second
    /// without the first, and the newest run is then an empty segment with the whole database behind a gap.
    #[test]
    fn two_segments_made_at_once_can_leave_a_gap_that_hides_the_database() {
        let bounds = Bounds { power_losses: 1, segments: 2, ..NONE };
        let database = without(|rules| rules.segments_made_one_at_a_time = false, bounds);
        assert_eq!(alone(&database, "every crash opens"), "every crash opens");
    }

    #[test]
    fn without_an_epoch_record_a_sequence_number_lost_to_a_power_loss_is_issued_again() {
        let database = without(|rules| rules.epoch_per_session = false, Bounds { commits: 2, power_losses: 1, ..NONE });
        let property = "no sequence number is issued twice";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn an_epoch_record_not_synced_before_the_first_commit_is_started_twice() {
        let bounds = Bounds { commits: 2, power_losses: 2, ..NONE };
        let database = without(|rules| rules.epoch_synced_before_first_commit = false, bounds);
        let property = "no sequence number is issued twice";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn a_segment_used_before_its_creation_is_synced_takes_acknowledged_commits_with_it() {
        let bounds = Bounds { commits: 2, power_losses: 1, segments: 1, ..NONE };
        let database = without(|rules| rules.segment_durable_before_use = false, bounds);
        let property = "what is acknowledged durable is on disk";
        assert_eq!(alone(&database, property), property);
    }

    /// Without the zeroing a session's first write does past its tail, too: that zeroing takes away the dead records
    /// as well at these bounds, and the seal does not rest on it.
    #[test]
    fn a_segment_left_without_a_seal_hides_the_next_one_behind_what_did_not_verify() {
        let bounds = Bounds { commits: 3, power_losses: 1, segments: 1, ..NONE };
        let neither = |rules: &mut Protocol| {
            rules.segment_sealed_before_roll = false;
            rules.a_session_zeroes_past_its_tail_before_its_first_record = false;
        };
        let database = without(neither, bounds);
        let property = "what is acknowledged durable is on disk";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn a_sync_that_publishes_what_it_finds_acknowledges_a_record_not_on_disk() {
        let database = without(|rules| rules.sync_publishes_what_it_noted = false, Bounds { commits: 2, ..NONE });
        let property = "what is acknowledged durable is on disk";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn without_the_in_progress_word_a_dead_writers_record_is_left_unpublished_in_the_chain() {
        let database = without(|rules| rules.in_progress_word = false, Bounds { commits: 2, deaths: 1, ..NONE });
        let report = check(&database).run();
        assert!(matches!(report.finding, Finding::Broken { .. }), "{report}");
        broken(report);
    }

    #[test]
    fn a_tail_that_steps_over_a_torn_record_loses_a_commit_with_the_power_on() {
        let bounds = Bounds { commits: 2, deaths: 1, die_alls: 1, ..NONE };
        let database = without(|rules| rules.unfinished_written_over = false, bounds);
        let property = "only a power loss loses a commit";
        assert_eq!(alone(&database, property), property);
    }

    #[test]
    fn without_the_output_gate_what_a_reader_released_is_lost() {
        let database = without(|rules| rules.output_gate = false, Bounds { commits: 1, power_losses: 1, ..NONE });
        let property = "nothing released is lost";
        assert_eq!(alone(&database, property), property);
    }

    /// Two things keep recovery from a checkpoint whose pages were reused, and either alone is enough in every run
    /// here: trying checkpoints newest commit first, and starting only from one whose tree verifies. A dead
    /// checkpointer's record can lie after one of a later commit, and its pages be reused under it. Tried in the
    /// order records lie, with no tree verified, recovery starts from it.
    #[test]
    fn a_recovery_that_neither_tries_by_commit_nor_verifies_starts_from_a_tree_that_is_not_whole() {
        let bounds = Bounds { commits: 3, checkpoints: 2, die_alls: 1, power_losses: 1, ..NONE };
        let neither = |rules: &mut Protocol| {
            rules.checkpoints_tried_by_commit = false;
            rules.checkpoint_tree_verified = false;
        };
        let database = Database { checkpointers: 2, ..without(neither, bounds) };
        assert_eq!(broken(check(&database).run()), "recovery starts from a whole tree");
        // And with either one, it holds.
        for one in [
            (|rules: &mut Protocol| rules.checkpoints_tried_by_commit = false) as fn(&mut Protocol),
            |rules: &mut Protocol| rules.checkpoint_tree_verified = false,
        ] {
            let database = Database { checkpointers: 2, ..without(one, bounds) };
            held("with one of the two", check(&database).run());
        }
    }

    /// Without the durable number the last record carries, recovery publishes only its checkpoint's commit, and
    /// a session that only reads never lets out what it read past it: what was durable before the crash is held
    /// back for as long as nobody writes.
    #[test]
    fn without_the_number_records_carry_a_session_that_only_reads_lets_out_nothing_past_its_checkpoint() {
        let bounds = Bounds { commits: 3, checkpoints: 1, deaths: 1, power_losses: 1, ..NONE };
        let report = check(&without(|_| {}, bounds))
            .sometimes(
                "a reader releases past the checkpoint before the first sync",
                holds::a_reader_releases_past_the_checkpoint_before_the_first_sync,
            )
            .run();
        assert!(matches!(report.finding, Finding::Unreached { .. }), "{report}");
    }

    /// An epoch commit numbered before its epoch is durable is a number a loss of power can take, and the next
    /// session, finding no record of that epoch, begins it again and gives the number to another commit.
    #[test]
    fn an_epoch_commit_numbered_before_its_epoch_is_durable_is_a_number_issued_twice() {
        let bounds = Bounds { commits: 2, power_losses: 2, ..NONE };
        let database = without(|rules| rules.numbered_once_the_epoch_is_durable = false, bounds);
        assert_eq!(broken(check(&database).run()), "no sequence number is issued twice");
    }

    /// What an open says it restored, with every way a write is cut short or left behind beside it: a writer that
    /// dies with records written, one that gives up, every process dying, the power going, and the last process
    /// closing with nothing under way. Looked at each of [`WINDOWS`]: the kernel looks at a record's most, which is
    /// somewhere between one position and the whole rest of the segment.
    #[test]
    fn an_open_says_it_restored_exactly_when_a_crash_cut_a_write_short() {
        let bounds = Bounds {
            commits: 2,
            parts: 1,
            deaths: 1,
            die_alls: 1,
            power_losses: 1,
            give_ups: 1,
            clean_closes: 1,
            ..NONE
        };
        for window in WINDOWS {
            let report = check(&Database { window, ..carrying_nothing(design(bounds)) })
                .always(WINDOWS_REACH, nothing_lies_past_the_windows)
                .sometimes(
                    "an open says it restored what every process dying cut",
                    holds::an_open_says_it_restored_what_every_process_dying_cut,
                )
                .sometimes(
                    "an open says it restored what the power cut",
                    holds::an_open_says_it_restored_what_the_power_cut,
                )
                .sometimes("an open comes after a clean close", holds::an_open_comes_after_a_clean_close)
                .sometimes("a writer gives up", holds::a_writer_gives_up)
                .run();
            held(
                match window {
                    1 => "restored, one position",
                    2 => "restored, two positions",
                    3 => "restored, three positions",
                    _ => "restored, the rest of the segment",
                },
                report,
            );
        }
    }

    /// The same with two power losses and a checkpoint, where zeros not yet on disk are taken and a recovery is cut
    /// short.
    #[test]
    fn an_open_says_it_restored_exactly_when_a_crash_cut_a_write_short_with_two_power_losses() {
        let bounds = Bounds { commits: 2, parts: 1, checkpoints: 1, power_losses: 2, clean_closes: 1, ..NONE };
        for window in WINDOWS {
            let report = check(&Database { window, ..carrying_nothing(design(bounds)) })
                .always(WINDOWS_REACH, nothing_lies_past_the_windows)
                .sometimes(
                    "an open says it restored what the power cut",
                    holds::an_open_says_it_restored_what_the_power_cut,
                )
                .sometimes("an open comes after a clean close", holds::an_open_comes_after_a_clean_close)
                .sometimes("the power takes zeros", holds::the_power_takes_zeros)
                .run();
            held(
                match window {
                    1 => "restored, two power losses",
                    2 => "restored, two power losses, two positions",
                    3 => "restored, two power losses, three positions",
                    _ => "restored, two power losses, wide",
                },
                report,
            );
        }
    }

    /// The same across a segment's seal.
    #[test]
    fn an_open_says_it_restored_exactly_when_a_crash_cut_a_write_short_across_segments() {
        let bounds =
            Bounds { commits: 2, parts: 1, power_losses: 1, segments: 1, give_ups: 1, clean_closes: 1, ..NONE };
        for window in WINDOWS {
            let report = check(&Database { window, ..carrying_nothing(design(bounds)) })
                .always(WINDOWS_REACH, nothing_lies_past_the_windows)
                .sometimes(
                    "an open says it restored what the power cut",
                    holds::an_open_says_it_restored_what_the_power_cut,
                )
                .sometimes("an open comes after a clean close", holds::an_open_comes_after_a_clean_close)
                .run();
            held(
                match window {
                    1 => "restored, two segments",
                    2 => "restored, two segments, two positions",
                    3 => "restored, two segments, three positions",
                    _ => "restored, two segments, wide",
                },
                report,
            );
        }
    }

    /// The windows the runs of what an open says it restored are made at: one, two and three positions past where
    /// reading stops, and the rest of the segment. In them nothing but zeros lies further than four positions past
    /// there while an open is under way, which the runs hold, so a window of four or more sees what the rest of the
    /// segment does: every window sees what one of these does.
    const WINDOWS: [usize; 4] = [1, 2, 3, ALL];
    const WINDOWS_REACH: &str = "nothing lies further past where reading stopped than the windows tell apart";

    /// While an open is under way, nothing but zeros lies further than four positions past where its reading stopped.
    fn nothing_lies_past_the_windows(state: &State) -> bool {
        state.system.recovery.filter(|at| at.read).is_none_or(|at| {
            let (segment, from) = at.end;
            state
                .system
                .segments
                .get(segment)
                .is_none_or(|held| held.cache.iter().skip(from + 4).all(|slot| super::zeros(Some(slot))))
        })
    }

    /// The property a design without one of the zeroing rules breaks, alone, one position past where reading stops.
    fn without_zeroing(rule: fn(&mut Protocol), bounds: Bounds, property: &str) -> String {
        alone(&without(rule, bounds), property)
    }

    /// Without zeroing what it found cut, an open that said it restored says so again after a session that only
    /// read, and a clean close.
    #[test]
    fn an_open_that_leaves_what_it_found_cut_says_it_again_after_a_clean_close() {
        let bounds = Bounds { commits: 1, parts: 1, die_alls: 1, clean_closes: 1, ..NONE };
        let found = without_zeroing(
            |rules| rules.an_open_zeroes_what_it_found_cut = false,
            bounds,
            "an open after a clean close says nothing",
        );
        assert_eq!(found, "an open after a clean close says nothing");
    }

    /// Without zeroing what it writes over, a mend of a dead writer's records leaves the end of them past a shorter
    /// record, and an open after a clean close says it restored.
    #[test]
    fn a_mend_that_leaves_what_it_writes_over_has_an_open_after_a_clean_close_say_it_restored() {
        let bounds = Bounds { commits: 2, parts: 1, deaths: 1, clean_closes: 1, ..NONE };
        let found = without_zeroing(
            |rules| rules.a_mend_zeroes_what_it_writes_over = false,
            bounds,
            "an open after a clean close says nothing",
        );
        assert_eq!(found, "an open after a clean close says nothing");
    }

    /// Without zeroing what it wrote, a writer that gives up leaves it past the next record, and an open after a
    /// clean close says it restored.
    #[test]
    fn a_give_up_that_leaves_what_it_wrote_has_an_open_after_a_clean_close_say_it_restored() {
        let bounds = Bounds { commits: 2, parts: 1, give_ups: 1, clean_closes: 1, ..NONE };
        let found = without_zeroing(
            |rules| rules.a_give_up_zeroes_what_it_wrote = false,
            bounds,
            "an open after a clean close says nothing",
        );
        assert_eq!(found, "an open after a clean close says nothing");
    }

    /// Without the close syncing them, the zeros an open wrote over what it found cut are lost to a power loss
    /// after a clean close, and the next open says it restored again.
    #[test]
    fn a_close_that_leaves_its_zeros_unsynced_has_an_open_after_it_say_it_restored() {
        let bounds = Bounds { commits: 1, parts: 1, power_losses: 2, clean_closes: 1, ..NONE };
        let found = without_zeroing(
            |rules| rules.a_close_syncs_its_zeros = false,
            bounds,
            "an open after a clean close says nothing",
        );
        assert_eq!(found, "an open after a clean close says nothing");
    }

    /// Without zeroing past its tail, a session's records reach what a write the power cut left past where the
    /// open looked, and the next open, after every process dies with nothing cut, says it restored.
    #[test]
    fn a_session_that_does_not_zero_past_its_tail_reaches_what_an_open_did_not_look_at() {
        let bounds = Bounds { commits: 2, power_losses: 1, die_alls: 1, ..NONE };
        let found = without_zeroing(
            |rules| rules.a_session_zeroes_past_its_tail_before_its_first_record = false,
            bounds,
            "an open says it restored only what a crash cut",
        );
        assert_eq!(found, "an open says it restored only what a crash cut");
    }
}
