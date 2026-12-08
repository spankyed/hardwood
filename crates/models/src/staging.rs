//! Staged values under replay and under a fall back: an extent a value was written into is never given to anything
//! else, and what a commit reads there is what was linked.
//!
//! `docs/design.md` stages anything big so that its bytes never enter the journal: lease its extents, fill and
//! sync them outside the writer lock, link them to their key in one small journaled commit. Five things make that
//! safe, and they are what this models:
//!
//! - **A lease is in the lock file and nowhere else.** It is no part of the tree, the journal or a checkpoint. A
//!   writer that dies gives it up with its own lock, and after a crash the lock file is not read, so an extent
//!   that was leased and never linked is simply free. No record reserves, and none has to free.
//! - **An ordinary commit's record names no pages.** Replay runs it through the normal write path, which allocates
//!   again and may choose differently. So replay keeps every extent that a link record still ahead of it names for
//!   that record.
//! - **A value's bytes are synced before the commit that links them.**
//! - **A freed extent waits for the checkpoint before the newest.** Recovery takes the newest checkpoint if its
//!   pages verify and the one before it if they do not, and replays from there. A commit it replays may read what
//!   was staged: an append reads a value's last chunk, an edit reads the pages of a tree that was built aside. So
//!   the bytes have to be there for as long as a recovery can start before the commit that freed them. A
//!   checkpoint holds what was freed at or before its commit, and nothing freed while it was being taken. And a
//!   recovery that falls back counts the checkpoint it could not take with the rest, because the run before the
//!   crash did, and may have given an extent out on the strength of it.
//! - **A recovery with processes attached leaves their leases.** After a sync has failed, recovery runs with
//!   every process still there (`poison.rs`), and a writer part-way through a value goes on filling its extent:
//!   nothing fences what it writes, and it does not look at the flag until it next wants the writer lock. So this
//!   recovery reads the leases in the lock file, as a recovery after a crash does not, and replay allocates
//!   around them. The writer is expired with every other process: its link is refused, and its lease goes when
//!   it lets the database go, or dies.
//!
//! **A value staged inside a write** (`docs/plan.md`, a restore of many trees, and long values inside a write) is
//! taken, filled, synced and linked by a writer that holds the writer lock from taking its extent to its link, so its
//! link is no turn of its own, and nothing looks at the flag as it begins. It takes no lease in the lock file: its
//! extent is the write's own, which nothing else is given, since nothing else allocates while the write holds the
//! lock. Here it is a lease, which nothing reads while the write holds the lock. Another process's sync that fails
//! meanwhile may leave what it filled and the OS held dirty marked clean, though it is not on the disk: the page
//! cache keeps the bytes, a sync after it writes nothing, and a read reads them from the cache. A recovery with
//! processes attached takes the writer lock, so it waits for the write. So the write looks at the flag again before
//! its link's record; one that did not would link a value a power loss then takes away. With [`Staging::in_write`]
//! every value is staged so, and it is read back before it is linked.
//!
//! An open takes no checkpoint, so the same tail can be replayed by one recovery after another, each choosing
//! afresh, with commits made in between. The model has two power losses for that.
//!
//! A checkpoint is two moves here: its commit is noted, and then the data file is synced and its record appended.
//! What is freed between the two is no part of it. The sync may lie, once: that is the fault the checkpoint before
//! the newest is kept for, and `journal.rs` has the rest of what a checkpoint is.
//!
//! What it leaves out: what a page holds beyond which commit wrote it, extents of more than one unit, a page that
//! is freed, a sync of a value's bytes or of the journal that lies, a crash during a recovery, and the journal's
//! own protocol. Of a sync that fails it has what matters to an extent: the processes are still there, and some
//! of the journal's unsynced stretch may be gone. Which pages the system gave up on is `failed_sync.rs`, and who
//! recovers and how each process finds out is `poison.rs`.
//!
//! Which extent is which makes no difference, nor which writer, so one state is visited for all that differ only
//! in that ([`Parted::canonical`]).

use crate::explore::{Parted, Whole};

/// How long an extent a commit freed waits before it is given out again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Wait {
    /// It does not: it is given out at once.
    Not,
    /// Until a checkpoint holds the commit that freed it.
    ForACheckpoint,
    /// Until the checkpoint before the newest holds the commit that freed it: two checkpoints.
    ForTheCheckpointBeforeTheNewest,
}

impl Wait {
    /// How many checkpoints must hold the commit that freed an extent.
    fn checkpoints(self) -> u8 {
        match self {
            Wait::Not => 0,
            Wait::ForACheckpoint => 1,
            Wait::ForTheCheckpointBeforeTheNewest => 2,
        }
    }
}

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// Replay gives an ordinary commit no extent that a link record still to be replayed names.
    pub named_ahead_withheld: bool,
    /// The allocator gives no commit and no other writer an extent that is leased.
    pub allocator_honours_leases: bool,
    /// A value's extents are synced before the commit that links them.
    pub fill_synced_before_link: bool,
    /// How long a freed extent waits.
    pub freed_extents_wait: Wait,
    /// A checkpoint counts toward that wait for what was freed at or before its commit, and not for what was freed
    /// after that, while its data was synced and before its record was appended.
    pub counted_from_the_checkpoint_s_commit: bool,
    /// Recovery counts every checkpoint the journal records, the one it could not take with the rest: what could
    /// be given out before the crash can be given out after it.
    pub recovery_counts_every_checkpoint_recorded: bool,
    /// A recovery with processes attached leaves each lease whose process still holds its own lock, and replay
    /// allocates around it.
    pub a_recovery_keeps_the_leases_of_the_attached: bool,
    /// A recovery with processes attached takes no checkpoint newer than the one the session's tree came from,
    /// which the lock file says. If that one does not verify it takes the one before, and never a newer one.
    pub a_recovery_with_the_attached_takes_none_newer_than_the_session_s: bool,
    /// A value staged inside a write is linked only if the flag is not set when its record is to be appended: the
    /// write looks again, since it looked only as it began.
    pub a_write_looks_at_the_flag_again_before_its_link: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        named_ahead_withheld: true,
        allocator_honours_leases: true,
        fill_synced_before_link: true,
        freed_extents_wait: Wait::ForTheCheckpointBeforeTheNewest,
        counted_from_the_checkpoint_s_commit: true,
        recovery_counts_every_checkpoint_recorded: true,
        a_recovery_keeps_the_leases_of_the_attached: true,
        a_recovery_with_the_attached_takes_none_newer_than_the_session_s: true,
        a_write_looks_at_the_flag_again_before_its_link: true,
    };
}

/// A data file of [`EXTENTS`] extents, two value writers, and how much may happen.
#[derive(Clone, Copy, Debug)]
pub struct Staging {
    /// The rules in force.
    pub protocol: Protocol,
    /// Ordinary commits made, each taking one extent.
    pub commits: u8,
    /// Values begun.
    pub values: u8,
    /// Commits that read a linked value's bytes.
    pub reads: u8,
    /// Linked values deleted.
    pub deletes: u8,
    /// Value writers that die mid-value while other processes live.
    pub deaths: u8,
    /// Checkpoints taken.
    pub checkpoints: u8,
    /// Checkpoints whose sync of the data file lies.
    pub lying_syncs: u8,
    /// Syncs that fail, each followed by a recovery with every process still attached.
    pub failed_syncs: u8,
    /// Power losses.
    pub power_losses: u8,
    /// Every value is staged inside a write that holds the writer lock from its lease to its link.
    pub in_write: bool,
}

/// How many extents the data file has.
pub const EXTENTS: usize = 3;

/// What the tree holds an extent as. A lease is not here.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Held {
    Free,
    /// The page of this commit.
    Page(u8),
    Linked(u8),
    /// Freed by a commit that this many checkpoints hold, which is not yet as many as it waits for.
    Freed(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Bytes {
    Nothing,
    Page(u8),
    Value(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Record {
    /// An ordinary commit, and which. Where its page went is not recorded.
    Commit(u8),
    Link {
        extent: u8,
        value: u8,
    },
    /// A commit that reads the bytes of the value linked in this extent, as an append to it does.
    Read {
        extent: u8,
    },
    /// The delete of a linked value, which frees its extent.
    Delete {
        extent: u8,
    },
}

/// A checkpoint: the tree as of one commit, which the data file held when the checkpoint's sync returned, if the
/// sync did what it said.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Checkpoint {
    held: [Held; EXTENTS],
    /// How many of the journal's records are at or before its commit.
    at: u8,
    /// How many were there when its own record was appended.
    recorded: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Writer {
    Idle,
    Staging {
        extent: u8,
        value: u8,
        filled: bool,
        synced: bool,
        linked: bool,
        /// A recovery has begun since it began the value: the flag is set, or the generation has moved.
        expired: bool,
    },
}

/// A recovery under way.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Replaying {
    /// Records replayed or passed over, from the head of the journal.
    done: u8,
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// An ordinary commit takes this extent.
    Commit(u8),
    /// A writer leases this extent for a new value. Nothing is journaled.
    Lease(usize, u8),
    /// It writes the value's bytes into the extent, outside the writer lock.
    Fill(usize),
    /// It syncs them.
    SyncFill(usize),
    /// It links the extent to its key, in a journaled commit, and the lease ends.
    Link(usize),
    /// It is done with the value.
    Done(usize),
    /// It dies, and its lease goes with it.
    Dies(usize),
    /// Expired by a recovery, it lets the database go, and its lease goes with its own lock.
    LetsGo(usize),
    /// A commit reads the bytes of the value linked in this extent.
    Read(u8),
    /// The value linked in this extent is deleted, in a journaled commit.
    Delete(u8),
    /// The journal is synced.
    SyncJournal,
    /// A checkpoint is begun: the newest commit is noted as the one it will hold.
    Note,
    /// The data file is synced, or the sync lies; the checkpoint's record is appended and the journal synced; and
    /// the journal is trimmed to the checkpoint before it.
    Record {
        /// The sync did what it said.
        synced: bool,
    },
    /// The power goes.
    PowerLoss {
        /// How many records of the journal are on disk.
        journal: u8,
        /// Which of the extents that were written and not synced are on disk all the same, a bit each.
        extents: u8,
    },
    /// A sync fails, the flag is set, and the next process to act begins recovery with every process still there.
    FailedSync {
        /// How many records of the journal can still be read: the rest the system gave up on and has dropped.
        journal: u8,
        /// Which of the extents written and not synced it gave up on and has dropped too, a bit each: they read
        /// as the disk has them.
        dropped: u8,
        /// Which of the extents the OS held dirty, and it did not drop, it marked clean though they are not on the
        /// disk, a bit each: they read as they were written, and no sync writes them until they are written again.
        clean: u8,
    },
    /// Recovery replays the next record; for an ordinary commit, giving it this extent.
    Replay(Option<u8>),
    /// Recovery opens. It takes no checkpoint: the journal is as it was.
    Open,
}

/// What the system holds: the tree's allocation, the two files, the lock file, and where each writer is.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct System {
    held: [Held; EXTENTS],
    /// The two checkpoints the journal records: the one before the newest, and the newest.
    checkpoints: [Checkpoint; 2],
    /// A checkpoint begun and not yet recorded.
    noted: Option<Checkpoint>,
    /// The lock file: which extents are leased, and to which writer.
    leased: [Option<u8>; EXTENTS],
    bytes: [Bytes; EXTENTS],
    bytes_disk: [Bytes; EXTENTS],
    /// The records since the commit of the checkpoint before the newest, and how many of them are synced.
    journal: Vec<Record>,
    synced: u8,
    writers: [Writer; 2],
    recovery: Option<Replaying>,
    /// The lock file: this session's tree came from the checkpoint before the newest. The recovery that opened
    /// the session could not take the newest, and none has been recorded since.
    fell_back: bool,
    /// No checkpoint recovery could take verified.
    refused: bool,
    /// How many commits have been made, which is the next one's number. No recovery sets it back.
    commits: u8,
    /// And how many values begun.
    values: u8,
    /// Extents marked clean by a failed sync though the disk does not have what is in them, a bit each.
    clean: u8,
    /// A sync failed while a write held the writer lock: the recovery waits for it to let the lock go.
    recovery_waits: bool,
    /// What that sync dropped, a bit each: it reads as the disk has it until the recovery replays it.
    dropped_waiting: u8,
    /// Extents a sync that lied left off the disk, a bit each: the device's cache has them, and the OS holds them
    /// clean, so a failed sync cannot mark them clean again. A sync that does not lie, or a write to one, ends it.
    lied: u8,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Ghost {
    /// An extent was given to a second owner.
    clobbered: bool,
    /// A commit read an extent that did not hold the value linked there.
    misread: bool,
    /// A writer filled an extent that was not leased to it.
    filled_unleased: bool,
    seen: Seen,
}

/// How much of what [`Staging`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    values: u8,
    reads: u8,
    deletes: u8,
    deaths: u8,
    checkpoints: u8,
    lying_syncs: u8,
    failed_syncs: u8,
    power_losses: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
struct Seen {
    /// Replay gave a commit an extent while a free one was kept from it.
    replayed_around: bool,
    replay_linked: bool,
    /// Replay linked a value that was leased before the checkpoint.
    spanned_checkpoint: bool,
    /// Values leased and not yet linked when a checkpoint was taken, a bit each.
    spanning: u8,
    /// A commit took an extent a dead writer had leased.
    reused_after_death: bool,
    /// A commit took an extent that was leased when the power went.
    reused_after_power_loss: bool,
    abandoned: u8,
    orphaned: u8,
    /// One tail was replayed by two recoveries, with a commit made in between.
    replayed_again: bool,
    /// The journal's length when recovery last opened.
    opened_at: u8,
    /// An extent a delete freed was given out again.
    freed_extent_reused: bool,
    freed: u8,
    /// Recovery started from the checkpoint before the newest.
    fell_back: bool,
    /// And did so after a freed extent had been given out again.
    fell_back_after_a_reuse: bool,
    /// Recovery took the newest checkpoint, which an earlier recovery had not been able to.
    taken_after_all: bool,
    /// The newest checkpoint is one a recovery fell back from.
    passed_over: bool,
    /// Replay replayed a commit that reads a value's bytes.
    replay_read: bool,
    /// A value was deleted while a checkpoint was being taken.
    freed_while_noted: bool,
    /// A recovery began with a writer part-way through a value and still there.
    recovered_under_a_writer: bool,
    /// A writer filled its extent while a recovery was under way.
    filled_during_recovery: bool,
    /// Replay gave a commit an extent while another was leased to a writer.
    replayed_around_a_lease: bool,
    /// A link's record was in the stretch of the journal a failed sync left unwritten, and was lost.
    link_lost: bool,
    /// A commit took an extent that a writer expired by a recovery had let go of.
    reused_after_letting_go: bool,
    let_go: u8,
    /// The power went after a recovery with processes attached.
    power_lost_after_a_failed_sync: bool,
    /// A recovery began under a writer in a session whose tree came from the checkpoint before the newest, and
    /// the newest verified.
    passed_over_one_that_verifies: bool,
    /// A recovery began under a writer and the checkpoint the session came from did not verify: a lie found only
    /// then. It took the one before.
    own_did_not_verify: bool,
    /// A recovery waited for a write that held the writer lock as a sync failed.
    waited_for_a_write: bool,
    /// A write that staged a value inside it found the flag set before its link, and linked nothing.
    refused_before_its_link: bool,
}

impl Checkpoint {
    /// The database as created: nothing held, nothing journaled.
    const EMPTY: Checkpoint = Checkpoint { held: [Held::Free; EXTENTS], at: 0, recorded: 0 };
}

/// `of`, an entry for each extent, with its extents renamed: `to[extent]` is an extent's new name.
fn placed<T: Copy>(of: [T; EXTENTS], to: [u8; EXTENTS]) -> [T; EXTENTS] {
    let mut placed = of;
    for (extent, each) in of.into_iter().enumerate() {
        placed[usize::from(to[extent])] = each;
    }
    placed
}

impl System {
    /// The extents written and not synced, a bit each: what a sync would write. One marked clean is not among them.
    fn unsynced(&self) -> u8 {
        let differ = (0..EXTENTS).fold(0, |all, at| all | (u8::from(self.bytes[at] != self.bytes_disk[at]) << at));
        differ & !self.clean
    }

    /// The writer that holds the writer lock across a value staged inside a write, if one does.
    fn holder(&self, in_write: bool) -> Option<usize> {
        let holds = |writer: &Writer| matches!(writer, Writer::Staging { linked: false, .. });
        if in_write { self.writers.iter().position(holds) } else { None }
    }

    /// The data file is synced: what is dirty reaches the disk, and what is marked clean does not.
    fn sync_data(&mut self) {
        for at in 0..EXTENTS {
            if self.clean & (1 << at) == 0 {
                self.bytes_disk[at] = self.bytes[at];
            }
        }
    }

    /// The extents that are leased, a bit each.
    fn leases(&self) -> u8 {
        (0..EXTENTS).fold(0, |all, at| all | (u8::from(self.leased[at].is_some()) << at))
    }

    /// This system with its extents renamed, and its two writers the other way round if `swapped`.
    fn renamed(&self, to: [u8; EXTENTS], swapped: bool) -> System {
        let name = |extent: u8| to[usize::from(extent)];
        let checkpoint = |of: Checkpoint| Checkpoint { held: placed(of.held, to), ..of };
        let writer = |of: Writer| match of {
            Writer::Idle => Writer::Idle,
            Writer::Staging { extent, value, filled, synced, linked, expired } => {
                Writer::Staging { extent: name(extent), value, filled, synced, linked, expired }
            }
        };
        let [first, second] = self.writers.map(writer);
        let owner = |who: Option<u8>| who.map(|who| if swapped { 1 - who } else { who });
        System {
            held: placed(self.held, to),
            checkpoints: self.checkpoints.map(checkpoint),
            noted: self.noted.map(checkpoint),
            leased: placed(self.leased.map(owner), to),
            bytes: placed(self.bytes, to),
            bytes_disk: placed(self.bytes_disk, to),
            journal: self
                .journal
                .iter()
                .map(|record| match *record {
                    Record::Commit(commit) => Record::Commit(commit),
                    Record::Link { extent, value } => Record::Link { extent: name(extent), value },
                    Record::Read { extent } => Record::Read { extent: name(extent) },
                    Record::Delete { extent } => Record::Delete { extent: name(extent) },
                })
                .collect(),
            writers: if swapped { [second, first] } else { [first, second] },
            clean: (0..EXTENTS).fold(0, |all, at| all | (((self.clean >> at) & 1) << to[at])),
            dropped_waiting: (0..EXTENTS).fold(0, |all, at| all | (((self.dropped_waiting >> at) & 1) << to[at])),
            lied: (0..EXTENTS).fold(0, |all, at| all | (((self.lied >> at) & 1) << to[at])),
            ..*self
        }
    }

    /// Every page the checkpoint's tree holds is there to be read.
    fn verifies(&self, checkpoint: &Checkpoint) -> bool {
        checkpoint.held.iter().zip(&self.bytes).all(|(held, there)| match held {
            Held::Page(commit) => *there == Bytes::Page(*commit),
            _ => true,
        })
    }

    /// A commit's page goes where the allocator said, over whatever bytes are there.
    fn place(&mut self, commit: u8, extent: u8) {
        self.held[usize::from(extent)] = Held::Page(commit);
        self.bytes[usize::from(extent)] = Bytes::Page(commit);
        self.clean &= !(1 << extent);
        self.lied &= !(1 << extent);
    }

    /// A writer's own lock is let go, by the writer or by its death, and what it leased with it.
    fn release(&mut self, who: usize) {
        for lease in &mut self.leased {
            if *lease == Some(who as u8) {
                *lease = None;
            }
        }
    }
}

impl Ghost {
    /// What the checks keep, with the extents renamed as [`System::renamed`] renames them. Nothing here says
    /// which writer.
    fn renamed(&self, to: [u8; EXTENTS]) -> Ghost {
        let bits = |of: u8| (0..EXTENTS).fold(0, |all, extent| all | (((of >> extent) & 1) << to[extent]));
        Ghost {
            seen: Seen {
                abandoned: bits(self.seen.abandoned),
                orphaned: bits(self.seen.orphaned),
                freed: bits(self.seen.freed),
                let_go: bits(self.seen.let_go),
                ..self.seen
            },
            ..*self
        }
    }

    /// A commit, made or replayed, was given this extent.
    fn given(&mut self, before: &System, extent: u8) {
        let at = usize::from(extent);
        self.clobbered |= before.held[at] != Held::Free || before.leased[at].is_some();
        self.seen.reused_after_death |= self.seen.orphaned & (1 << extent) != 0;
        self.seen.reused_after_power_loss |= self.seen.abandoned & (1 << extent) != 0;
        self.seen.freed_extent_reused |= self.seen.freed & (1 << extent) != 0;
        self.seen.reused_after_letting_go |= self.seen.let_go & (1 << extent) != 0;
    }
}

impl Staging {
    /// The extents replay keeps an ordinary commit off, a bit each: those a link still ahead names.
    fn withheld(&self, system: &System) -> u8 {
        match system.recovery {
            Some(Replaying { done, .. }) if self.protocol.named_ahead_withheld => {
                system.journal[usize::from(done)..].iter().fold(0, |all, record| {
                    all | match record {
                        Record::Link { extent, .. } => 1 << extent,
                        Record::Commit(_) | Record::Read { .. } | Record::Delete { .. } => 0,
                    }
                })
            }
            _ => 0,
        }
    }

    /// The extents a commit or a lease may be given.
    fn free(&self, system: &System) -> impl Iterator<Item = u8> {
        let (held, leased, withheld) = (system.held, system.leased, self.withheld(system));
        let honoured = self.protocol.allocator_honours_leases;
        (0..EXTENTS as u8).filter(move |&extent| {
            let at = usize::from(extent);
            held[at] == Held::Free && !(honoured && leased[at].is_some()) && withheld & (1 << extent) == 0
        })
    }

    /// What an extent is held as once this many checkpoints hold the commit that freed it.
    fn freed(&self, checkpoints: u8) -> Held {
        if checkpoints >= self.protocol.freed_extents_wait.checkpoints() {
            Held::Free
        } else {
            Held::Freed(checkpoints)
        }
    }

    /// How many of the checkpoints recovery counts hold the commit of the record at `index`.
    fn holding(&self, system: &System, index: u8) -> u8 {
        let [before, newest] = &system.checkpoints;
        let holds = |checkpoint: &Checkpoint| {
            index < if self.protocol.counted_from_the_checkpoint_s_commit { checkpoint.at } else { checkpoint.recorded }
        };
        let newest_counts = !system.fell_back || self.protocol.recovery_counts_every_checkpoint_recorded;
        u8::from(holds(before)) + u8::from(newest_counts && holds(newest))
    }

    /// Recovery begins. With nobody there it takes the newest checkpoint if its pages verify, and the one before
    /// it if they do not. With processes attached it takes the one their session's tree came from.
    fn recover(&self, system: &mut System, attached: bool) {
        system.noted = None;
        let [before, newest] = system.checkpoints;
        let none_newer = attached && self.protocol.a_recovery_with_the_attached_takes_none_newer_than_the_session_s;
        // The newest is newer than the session's own if the session came from the one before it.
        let may_take_the_newest = !(none_newer && system.fell_back);
        let (from, fell_back) = if may_take_the_newest && system.verifies(&newest) {
            (newest, false)
        } else if system.verifies(&before) {
            (before, true)
        } else {
            system.refused = true;
            return;
        };
        system.fell_back = fell_back;
        // The allocation is that checkpoint's until the tail is replayed. What its tree has as freed, it holds
        // itself, and so does the newest if recovery fell back and counts it.
        let more = 1 + u8::from(fell_back && self.protocol.recovery_counts_every_checkpoint_recorded);
        system.held = from.held.map(|held| match held {
            Held::Freed(checkpoints) => self.freed(checkpoints + more),
            held => held,
        });
        system.recovery = Some(Replaying { done: from.at });
    }

    /// A recovery with processes attached begins, reading their leases or not.
    fn recover_with_the_attached(&self, system: &mut System) {
        if !self.protocol.a_recovery_keeps_the_leases_of_the_attached {
            system.leased = [None; EXTENTS];
        }
        self.recover(system, true);
    }

    /// A write that held the writer lock across a value lets it go: a recovery that waited for it begins.
    fn let_the_lock_go(&self, system: &mut System) {
        if system.recovery_waits && system.holder(self.in_write).is_none() {
            (system.recovery_waits, system.dropped_waiting) = (false, 0);
            self.recover_with_the_attached(system);
        }
    }

    /// What a writer part-way through a value may do that needs no lock but its own, whatever else is going on.
    fn outside_the_writer_lock(&self, system: &System, spent: &Spent, who: usize, actions: &mut Vec<Action>) {
        let Writer::Staging { filled, synced, linked, expired, .. } = system.writers[who] else { return };
        if !filled {
            actions.push(Action::Fill(who));
        } else if !synced {
            actions.push(Action::SyncFill(who));
        }
        if !linked && spent.deaths < self.deaths {
            actions.push(Action::Dies(who));
        }
        if expired {
            actions.push(Action::LetsGo(who));
        }
    }
}

impl Parted for Staging {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            held: [Held::Free; EXTENTS],
            checkpoints: [Checkpoint::EMPTY; 2],
            noted: None,
            leased: [None; EXTENTS],
            bytes: [Bytes::Nothing; EXTENTS],
            bytes_disk: [Bytes::Nothing; EXTENTS],
            journal: Vec::new(),
            synced: 0,
            writers: [Writer::Idle; 2],
            recovery: None,
            fell_back: false,
            refused: false,
            commits: 0,
            values: 0,
            clean: 0,
            recovery_waits: false,
            dropped_waiting: 0,
            lied: 0,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    /// Which extent is which and which writer is which make no difference to what can happen, so of the states
    /// that differ only in that, the least is visited for all.
    fn canonical(&self, state: State) -> State {
        const NAMES: [[u8; EXTENTS]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let renamed = NAMES.iter().flat_map(|to| {
            [false, true].map(|swapped| Whole {
                system: state.system.renamed(*to, swapped),
                ghost: state.ghost.renamed(*to),
                spent: state.spent,
            })
        });
        renamed.min().expect("a state is one of its own renamings")
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        if system.refused {
            return actions;
        }
        if let Some(Replaying { done, .. }) = system.recovery {
            match system.journal.get(usize::from(done)) {
                Some(Record::Commit(_)) => {
                    actions.extend(self.free(system).map(|extent| Action::Replay(Some(extent))));
                }
                Some(_) => actions.push(Action::Replay(None)),
                None => actions.push(Action::Open),
            }
            // After a power loss there is no writer. After a failed sync they are all still there.
            for who in 0..system.writers.len() {
                self.outside_the_writer_lock(system, spent, who, &mut actions);
            }
            return actions;
        }
        if spent.power_losses < self.power_losses {
            // Any of what was written and not synced may have reached the disk, and any may not.
            let unsynced = system.unsynced();
            for journal in system.synced..=system.journal.len() as u8 {
                let mut extents = unsynced;
                loop {
                    actions.push(Action::PowerLoss { journal, extents });
                    if extents == 0 {
                        break;
                    }
                    extents = (extents - 1) & unsynced;
                }
            }
        }
        if spent.failed_syncs < self.failed_syncs && !system.recovery_waits {
            // Any of the records that were not synced may be ones the system has given up on and dropped; and of
            // what the OS holds dirty, what it did not drop it may have marked clean.
            let unsynced = system.unsynced();
            for journal in system.synced..=system.journal.len() as u8 {
                let mut dropped = unsynced;
                loop {
                    let may_be_clean = unsynced & !dropped & !system.lied;
                    let mut clean = may_be_clean;
                    loop {
                        actions.push(Action::FailedSync { journal, dropped, clean });
                        if clean == 0 {
                            break;
                        }
                        clean = (clean - 1) & may_be_clean;
                    }
                    if dropped == 0 {
                        break;
                    }
                    dropped = (dropped - 1) & unsynced;
                }
            }
        }
        // A write that stages a value inside it holds the writer lock until it links or lets go: nothing else that
        // needs the lock is done meanwhile.
        let held = system.holder(self.in_write);
        if held.is_some() {
            for who in 0..system.writers.len() {
                self.outside_the_writer_lock(system, spent, who, &mut actions);
                if Some(who) == held
                    && let Writer::Staging { extent, value, synced, expired, .. } = system.writers[who]
                {
                    let looks = self.protocol.a_write_looks_at_the_flag_again_before_its_link;
                    // Synced, it is read back, from the page cache: what a failed sync dropped reads as the disk has
                    // it, and what it marked clean reads as it was written.
                    let read_back = system.bytes[usize::from(extent)] == Bytes::Value(value);
                    if synced && read_back && !(expired && looks) {
                        actions.push(Action::Link(who));
                    }
                }
            }
            if usize::from(system.synced) < system.journal.len() {
                actions.push(Action::SyncJournal);
            }
            return actions;
        }
        if spent.commits < self.commits {
            actions.extend(self.free(system).map(Action::Commit));
        }
        for (who, writer) in system.writers.iter().enumerate() {
            match *writer {
                Writer::Idle if spent.values < self.values => {
                    actions.extend(self.free(system).map(|extent| Action::Lease(who, extent)));
                }
                Writer::Idle => {}
                Writer::Staging { filled, synced, linked, expired, .. } => {
                    self.outside_the_writer_lock(system, spent, who, &mut actions);
                    // What it does under the writer lock is refused once a recovery has expired it.
                    let ready = if self.protocol.fill_synced_before_link { synced } else { filled };
                    if ready && !linked && !expired {
                        actions.push(Action::Link(who));
                    }
                    if synced && linked && !expired {
                        actions.push(Action::Done(who));
                    }
                }
            }
        }
        let linked =
            || (0..EXTENTS as u8).filter(|&extent| matches!(system.held[usize::from(extent)], Held::Linked(_)));
        if spent.reads < self.reads {
            actions.extend(linked().map(Action::Read));
        }
        if spent.deletes < self.deletes {
            actions.extend(linked().map(Action::Delete));
        }
        if usize::from(system.synced) < system.journal.len() {
            actions.push(Action::SyncJournal);
        }
        match system.noted {
            // A checkpoint with no commit after the newest one's would be the newest one again.
            None => {
                let news = system.journal.len() > usize::from(system.checkpoints[1].at);
                if spent.checkpoints < self.checkpoints && news {
                    actions.push(Action::Note);
                }
            }
            Some(_) => {
                actions.push(Action::Record { synced: true });
                // With nothing to sync, a sync that lies is one that does not.
                if spent.lying_syncs < self.lying_syncs && system.unsynced() != 0 {
                    actions.push(Action::Record { synced: false });
                }
            }
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let wrong = |system: &System| -> ! { unreachable!("{action:?} in {system:?}") };
        match *action {
            Action::Commit(extent) => {
                let commit = system.commits;
                system.commits += 1;
                system.place(commit, extent);
                system.journal.push(Record::Commit(commit));
            }
            Action::Lease(who, extent) => {
                let value = system.values;
                system.values += 1;
                system.leased[usize::from(extent)] = Some(who as u8);
                system.writers[who] =
                    Writer::Staging { extent, value, filled: false, synced: false, linked: false, expired: false };
            }
            Action::Fill(who) => {
                let Writer::Staging { extent, value, synced, linked, expired, .. } = system.writers[who] else {
                    wrong(&system)
                };
                system.bytes[usize::from(extent)] = Bytes::Value(value);
                system.clean &= !(1 << extent);
                system.lied &= !(1 << extent);
                system.writers[who] = Writer::Staging { extent, value, filled: true, synced, linked, expired };
            }
            Action::SyncFill(who) => {
                let Writer::Staging { extent, value, linked, expired, .. } = system.writers[who] else {
                    wrong(&system)
                };
                // What a failed sync marked clean is not written: the sync returns, and the disk is as it was.
                if system.clean & (1 << extent) == 0 {
                    system.bytes_disk[usize::from(extent)] = system.bytes[usize::from(extent)];
                }
                system.writers[who] = Writer::Staging { extent, value, filled: true, synced: true, linked, expired };
            }
            Action::Link(who) => {
                let Writer::Staging { extent, value, synced, expired, .. } = system.writers[who] else {
                    wrong(&system)
                };
                system.held[usize::from(extent)] = Held::Linked(value);
                system.release(who);
                system.journal.push(Record::Link { extent, value });
                system.writers[who] = Writer::Staging { extent, value, filled: true, synced, linked: true, expired };
                self.let_the_lock_go(&mut system);
            }
            Action::Done(who) => system.writers[who] = Writer::Idle,
            // Its own lock is released, and its leases with it: no commit, no record.
            Action::Dies(who) | Action::LetsGo(who) => {
                system.release(who);
                system.writers[who] = Writer::Idle;
                self.let_the_lock_go(&mut system);
            }
            Action::Read(extent) => system.journal.push(Record::Read { extent }),
            Action::Delete(extent) => {
                system.held[usize::from(extent)] = self.freed(0);
                system.journal.push(Record::Delete { extent });
            }
            Action::SyncJournal => system.synced = system.journal.len() as u8,
            Action::Note => {
                system.noted = Some(Checkpoint { held: system.held, at: system.journal.len() as u8, recorded: 0 });
            }
            Action::Record { synced } => {
                let Some(noted) = system.noted.take() else { wrong(&system) };
                if synced {
                    system.sync_data();
                    system.lied = 0;
                } else {
                    // The sync lied: what it did not write is in the device's cache, and the OS holds it clean.
                    system.lied |= system.unsynced();
                }
                // The checkpoint's record is appended, and the journal synced with it.
                let recorded = system.journal.len() as u8;
                system.synced = recorded;
                // One more checkpoint holds what was freed at or before its commit: what its tree has as freed.
                for (held, then) in system.held.iter_mut().zip(&noted.held) {
                    if let Held::Freed(checkpoints) = *held {
                        let counts =
                            matches!(then, Held::Freed(_)) || !self.protocol.counted_from_the_checkpoint_s_commit;
                        if counts {
                            *held = self.freed(checkpoints + 1);
                        }
                    }
                }
                system.checkpoints = [system.checkpoints[1], Checkpoint { recorded, ..noted }];
                system.fell_back = false;
                // The journal is trimmed to the commit of the checkpoint that is now the one before the newest.
                let trimmed = system.checkpoints[0].at;
                system.journal.drain(..usize::from(trimmed));
                for checkpoint in &mut system.checkpoints {
                    checkpoint.at -= trimmed;
                    checkpoint.recorded -= trimmed;
                }
                system.synced -= trimmed;
            }
            Action::PowerLoss { journal, extents } => {
                system.journal.truncate(usize::from(journal));
                system.synced = journal;
                // The page cache and the lock file are gone: nothing is leased, and nobody is there.
                for at in 0..EXTENTS {
                    if extents & (1 << at) != 0 {
                        system.bytes_disk[at] = system.bytes[at];
                    }
                }
                system.bytes = system.bytes_disk;
                system.leased = [None; EXTENTS];
                system.writers = [Writer::Idle; 2];
                (system.clean, system.recovery_waits, system.dropped_waiting, system.lied) = (0, false, 0, 0);
                self.recover(&mut system, false);
            }
            Action::FailedSync { journal, dropped, clean } => {
                // Every process is still there, and the page cache with them, but for what the system gave up
                // on. What it has dropped of the journal's unsynced stretch is gone, and the rest of it is
                // appended again.
                system.journal.truncate(usize::from(journal));
                for at in 0..EXTENTS {
                    if dropped & (1 << at) != 0 {
                        system.bytes[at] = system.bytes_disk[at];
                    }
                }
                system.clean |= clean;
                // The flag is set from here until recovery ends, and then the generation has moved: either way a
                // writer that began a value before this links nothing.
                for writer in &mut system.writers {
                    if let Writer::Staging { expired, .. } = writer {
                        *expired = true;
                    }
                }
                // A recovery takes the writer lock, and waits for a write that holds it.
                if system.holder(self.in_write).is_some() {
                    system.recovery_waits = true;
                    system.dropped_waiting = dropped;
                } else {
                    self.recover_with_the_attached(&mut system);
                }
            }
            Action::Replay(given) => {
                let Some(Replaying { done }) = system.recovery else { wrong(&system) };
                match system.journal[usize::from(done)] {
                    Record::Commit(commit) => system.place(commit, given.expect("a commit is given an extent")),
                    Record::Link { extent, value } => system.held[usize::from(extent)] = Held::Linked(value),
                    Record::Read { .. } => {}
                    Record::Delete { extent } => {
                        system.held[usize::from(extent)] = self.freed(self.holding(&system, done));
                    }
                }
                system.recovery = Some(Replaying { done: done + 1 });
            }
            // It takes no checkpoint: the journal is as it was.
            Action::Open => system.recovery = None,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        let mut ghost = *ghost;
        let wrong = || -> ! { unreachable!("{action:?} in {before:?}") };
        let staging = |who: usize| match before.writers[who] {
            Writer::Staging { extent, .. } => extent,
            Writer::Idle => wrong(),
        };
        match *action {
            Action::Commit(extent) => ghost.given(before, extent),
            Action::Lease(_, extent) => {
                ghost.clobbered |= before.leased[usize::from(extent)].is_some();
                ghost.seen.freed_extent_reused |= ghost.seen.freed & (1 << extent) != 0;
            }
            Action::Fill(who) => {
                ghost.filled_unleased |= before.leased[usize::from(staging(who))] != Some(who as u8);
                ghost.seen.filled_during_recovery |= before.recovery.is_some();
            }
            Action::Link(who) => ghost.clobbered |= before.held[usize::from(staging(who))] != Held::Free,
            Action::Dies(who) => ghost.seen.orphaned |= 1 << staging(who),
            Action::LetsGo(who) => {
                let extent = staging(who);
                ghost.seen.let_go |= u8::from(before.leased[usize::from(extent)] == Some(who as u8)) << extent;
                ghost.seen.refused_before_its_link |= before.holder(self.in_write) == Some(who)
                    && matches!(before.writers[who], Writer::Staging { synced: true, .. });
            }
            Action::Read(extent) => {
                let Held::Linked(value) = before.held[usize::from(extent)] else { wrong() };
                ghost.misread |= before.bytes[usize::from(extent)] != Bytes::Value(value);
            }
            Action::Delete(extent) => {
                ghost.seen.freed |= 1 << extent;
                ghost.seen.freed_while_noted |= before.noted.is_some();
            }
            Action::Note => {
                for writer in &before.writers {
                    if let Writer::Staging { value, linked: false, .. } = *writer {
                        ghost.seen.spanning |= 1 << value;
                    }
                }
            }
            Action::Record { .. } => {
                ghost.seen.passed_over = false;
                let trimmed = (before.journal.len() - after.journal.len()) as u8;
                ghost.seen.opened_at = ghost.seen.opened_at.saturating_sub(trimmed);
            }
            Action::PowerLoss { .. } => {
                ghost.seen.abandoned |= before.leases();
                ghost.seen.power_lost_after_a_failed_sync |= ghost.seen.recovered_under_a_writer;
                if after.recovery.is_some() {
                    let fell_back = after.fell_back;
                    ghost.seen.taken_after_all |= !fell_back && ghost.seen.passed_over;
                    ghost.seen.passed_over |= fell_back;
                    ghost.seen.fell_back |= fell_back;
                    ghost.seen.fell_back_after_a_reuse |= fell_back && ghost.seen.freed_extent_reused;
                }
            }
            Action::FailedSync { journal, .. } => {
                ghost.seen.waited_for_a_write |= after.recovery_waits;
                let mid_value = |writer: &Writer| matches!(writer, Writer::Staging { linked: false, .. });
                let under_a_writer = before.writers.iter().any(mid_value);
                ghost.seen.recovered_under_a_writer |= under_a_writer;
                ghost.seen.passed_over_one_that_verifies |=
                    under_a_writer && before.fell_back && after.verifies(&after.checkpoints[1]);
                ghost.seen.own_did_not_verify |= under_a_writer && !before.fell_back && after.fell_back;
                let lost = &before.journal[usize::from(journal)..];
                ghost.seen.link_lost |= lost.iter().any(|record| matches!(record, Record::Link { .. }));
            }
            Action::Replay(given) => {
                let Some(Replaying { done }) = before.recovery else { wrong() };
                match before.journal[usize::from(done)] {
                    Record::Commit(_) => {
                        let free_and_kept = (0..EXTENTS as u8).any(|extent| {
                            before.held[usize::from(extent)] == Held::Free && self.withheld(before) & (1 << extent) != 0
                        });
                        ghost.seen.replayed_around |= free_and_kept;
                        ghost.seen.replayed_around_a_lease |= before.leases() != 0;
                        let from = before.checkpoints[usize::from(!before.fell_back)].at;
                        ghost.seen.replayed_again |= from < ghost.seen.opened_at && done >= ghost.seen.opened_at;
                        ghost.given(before, given.expect("a commit is given an extent"));
                    }
                    Record::Link { extent, value } => {
                        ghost.clobbered |= before.held[usize::from(extent)] != Held::Free;
                        ghost.seen.replay_linked = true;
                        ghost.seen.spanned_checkpoint |= ghost.seen.spanning & (1 << value) != 0;
                    }
                    Record::Read { extent } => {
                        ghost.seen.replay_read = true;
                        match before.held[usize::from(extent)] {
                            Held::Linked(value) => {
                                ghost.misread |= before.bytes[usize::from(extent)] != Bytes::Value(value);
                            }
                            _ => ghost.clobbered = true,
                        }
                    }
                    Record::Delete { extent } => {
                        ghost.clobbered |= !matches!(before.held[usize::from(extent)], Held::Linked(_));
                        ghost.seen.freed |= 1 << extent;
                    }
                }
            }
            Action::Open => ghost.seen.opened_at = before.journal.len() as u8,
            Action::SyncFill(_) | Action::Done(_) | Action::SyncJournal => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Commit(_) => spent.commits += 1,
            Action::Lease(..) => spent.values += 1,
            Action::Read(_) => spent.reads += 1,
            Action::Delete(_) => spent.deletes += 1,
            Action::Dies(_) => spent.deaths += 1,
            Action::Note => spent.checkpoints += 1,
            Action::Record { synced: false } => spent.lying_syncs += 1,
            Action::FailedSync { .. } => spent.failed_syncs += 1,
            Action::PowerLoss { .. } => spent.power_losses += 1,
            Action::Fill(_)
            | Action::SyncFill(_)
            | Action::Link(_)
            | Action::Done(_)
            | Action::LetsGo(_)
            | Action::SyncJournal
            | Action::Record { synced: true }
            | Action::Replay(_)
            | Action::Open => {}
        }
        spent
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Bytes, EXTENTS, Held, State, Writer};

    /// No extent is given to two owners: a commit to a leased or held one, a link to one the tree already holds.
    pub fn no_extent_is_given_twice(state: &State) -> bool {
        !state.ghost.clobbered
    }

    /// A writer fills only an extent that is leased to it.
    pub fn no_writer_fills_an_extent_it_holds_no_lease_on(state: &State) -> bool {
        !state.ghost.filled_unleased
    }

    /// An extent the tree holds as a commit's page holds that page; or, while a recovery waits for a write, one the
    /// failed sync dropped reads as the disk has it, which the recovery replays once it has the lock.
    pub fn a_page_is_where_its_commit_put_it(state: &State) -> bool {
        let system = &state.system;
        (0..EXTENTS).all(|at| match system.held[at] {
            Held::Page(commit) => {
                system.bytes[at] == Bytes::Page(commit)
                    || (system.dropped_waiting & (1 << at) != 0 && system.bytes[at] == system.bytes_disk[at])
            }
            _ => true,
        })
    }

    /// Once the database is open, a linked value's extent holds that value's bytes.
    pub fn a_linked_value_has_its_bytes(state: &State) -> bool {
        state.system.recovery.is_some()
            || state.system.held.iter().zip(&state.system.bytes).all(|(held, bytes)| match held {
                Held::Linked(value) => *bytes == Bytes::Value(*value),
                _ => true,
            })
    }

    /// A commit that reads a linked value's bytes, the first time or when it is replayed, reads that value's.
    pub fn a_commit_reads_what_was_linked(state: &State) -> bool {
        !state.ghost.misread
    }

    /// Recovery never refuses the files a crash left.
    pub fn recovery_never_refuses(state: &State) -> bool {
        !state.system.refused
    }

    /// Every lease is held by a writer that is there and part-way through a value in that extent: none outlives
    /// its writer.
    pub fn no_lease_outlives_its_writer(state: &State) -> bool {
        state.system.leased.iter().enumerate().all(|(at, lease)| match lease {
            Some(who) => match state.system.writers[usize::from(*who)] {
                Writer::Staging { extent, linked, .. } => usize::from(extent) == at && !linked,
                Writer::Idle => false,
            },
            None => true,
        })
    }

    /// The database is open and no value is part-written by a live writer.
    pub fn at_rest(state: &State) -> bool {
        state.system.recovery.is_none()
            && state.system.writers.iter().all(|writer| !matches!(writer, Writer::Staging { .. }))
    }

    /// A recovery waited for a write that held the writer lock as a sync failed.
    pub fn a_recovery_waits_for_a_write(state: &State) -> bool {
        state.ghost.seen.waited_for_a_write
    }

    /// A write that staged a value inside it found the flag set before its link, and let the value go.
    pub fn a_write_is_refused_before_its_link(state: &State) -> bool {
        state.ghost.seen.refused_before_its_link
    }

    /// Recovery refused the files, and the run goes no further from there.
    pub fn refused(state: &State) -> bool {
        state.system.refused
    }

    /// Replay gave a commit an extent while it was kept off a free one.
    pub fn replay_allocates_around_a_named_extent(state: &State) -> bool {
        state.ghost.seen.replayed_around
    }

    /// Replay linked a value.
    pub fn replay_links_a_value(state: &State) -> bool {
        state.ghost.seen.replay_linked
    }

    /// Replay linked a value whose lease was taken before the checkpoint.
    pub fn a_value_spans_a_checkpoint(state: &State) -> bool {
        state.ghost.seen.spanned_checkpoint
    }

    /// A commit took an extent a dead writer had leased, with no commit in between to free it.
    pub fn a_dead_writers_extent_is_used_again(state: &State) -> bool {
        state.ghost.seen.reused_after_death
    }

    /// A commit took an extent that was leased when the power went.
    pub fn an_extent_leased_at_a_power_loss_is_used_again(state: &State) -> bool {
        state.ghost.seen.reused_after_power_loss
    }

    /// A second recovery replayed, with records the first replayed, a commit made after the first opened.
    pub fn one_tail_is_replayed_twice(state: &State) -> bool {
        state.ghost.seen.replayed_again
    }

    /// An extent a delete freed was given out again.
    pub fn a_freed_extent_is_used_again(state: &State) -> bool {
        state.ghost.seen.freed_extent_reused
    }

    /// Recovery started from the checkpoint before the newest, because the newest did not verify.
    pub fn recovery_falls_back(state: &State) -> bool {
        state.ghost.seen.fell_back
    }

    /// Recovery fell back after an extent a delete freed had been given out again.
    pub fn recovery_falls_back_after_a_freed_extent_is_used_again(state: &State) -> bool {
        state.ghost.seen.fell_back_after_a_reuse
    }

    /// A recovery took the newest checkpoint after an earlier one had fallen back from it: what the sync lied
    /// about had reached the disk since.
    pub fn a_checkpoint_fallen_back_from_is_taken_after_all(state: &State) -> bool {
        state.ghost.seen.taken_after_all
    }

    /// Replay replayed a commit that reads a value's bytes.
    pub fn replay_reads_a_value(state: &State) -> bool {
        state.ghost.seen.replay_read
    }

    /// A value was deleted between a checkpoint's commit being noted and its record being appended.
    pub fn a_value_is_deleted_while_a_checkpoint_is_taken(state: &State) -> bool {
        state.ghost.seen.freed_while_noted
    }

    /// A recovery began with a writer part-way through a value and still there.
    pub fn a_recovery_begins_under_a_writer(state: &State) -> bool {
        state.ghost.seen.recovered_under_a_writer
    }

    /// A writer filled its extent while a recovery was under way.
    pub fn a_writer_fills_during_a_recovery(state: &State) -> bool {
        state.ghost.seen.filled_during_recovery
    }

    /// Replay gave a commit an extent while another was leased to a writer.
    pub fn replay_allocates_around_a_lease(state: &State) -> bool {
        state.ghost.seen.replayed_around_a_lease
    }

    /// A link's record was in the stretch of the journal a failed sync left unwritten, and was lost.
    pub fn a_link_is_lost_with_a_failed_sync(state: &State) -> bool {
        state.ghost.seen.link_lost
    }

    /// A commit took an extent that a writer expired by a recovery had let go of.
    pub fn an_expired_writers_extent_is_used_again(state: &State) -> bool {
        state.ghost.seen.reused_after_letting_go
    }

    /// The power went after a recovery with processes attached.
    pub fn the_power_goes_after_a_failed_sync(state: &State) -> bool {
        state.ghost.seen.power_lost_after_a_failed_sync
    }

    /// A recovery began under a writer, found that the checkpoint its session came from did not verify, and took
    /// the one before.
    pub fn a_recovery_under_a_writer_finds_its_own_checkpoint_does_not_verify(state: &State) -> bool {
        state.ghost.seen.own_did_not_verify
    }

    /// A recovery began under a writer and did not take the newest checkpoint, though its pages verified: the
    /// session had fallen back from it.
    pub fn a_recovery_under_a_writer_passes_over_a_checkpoint_that_verifies(state: &State) -> bool {
        state.ghost.seen.passed_over_one_that_verifies
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::holds;
    use super::{Protocol, Staging, Wait};
    use crate::explore::{Check, Finding, Model as _, reached};

    fn check(model: &Staging) -> Check<'_, Staging> {
        Check::new(model)
            .may_end(|state| holds::at_rest(state) || holds::refused(state))
            .limit(40_000_000)
            .always("no extent is given twice", holds::no_extent_is_given_twice)
            .always("a linked value has its bytes", holds::a_linked_value_has_its_bytes)
            .always("a commit reads what was linked", holds::a_commit_reads_what_was_linked)
            .always("recovery never refuses", holds::recovery_never_refuses)
            .always("no lease outlives its writer", holds::no_lease_outlives_its_writer)
            .always(
                "no writer fills an extent it holds no lease on",
                holds::no_writer_fills_an_extent_it_holds_no_lease_on,
            )
            .always("a page is where its commit put it", holds::a_page_is_where_its_commit_put_it)
    }

    /// The property a run broke and how it got there, or what else the run found.
    fn broken(model: &Staging) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("staging: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("staging:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const NONE: Staging = Staging {
        protocol: Protocol::DESIGN,
        commits: 0,
        values: 0,
        reads: 0,
        deletes: 0,
        deaths: 0,
        checkpoints: 0,
        lying_syncs: 0,
        failed_syncs: 0,
        power_losses: 0,
        in_write: false,
    };

    /// Replay, and one tail replayed by two recoveries: no checkpoint's sync lies, so recovery never falls back.
    const REPLAY: Staging =
        Staging { commits: 2, values: 2, deletes: 1, deaths: 1, checkpoints: 1, power_losses: 2, ..NONE };

    /// A fall back: three checkpoints, the sync of one of which lies, and a commit that reads a value.
    const FALL_BACK: Staging = Staging {
        commits: 1,
        values: 2,
        reads: 1,
        deletes: 1,
        checkpoints: 3,
        lying_syncs: 1,
        power_losses: 1,
        ..NONE
    };

    /// A fall back and a recovery after it.
    const FALL_BACK_TWICE: Staging = Staging { checkpoints: 2, power_losses: 2, ..FALL_BACK };

    /// A sync that fails, with two writers there, and a power loss.
    const ATTACHED: Staging = Staging {
        commits: 2,
        values: 2,
        deletes: 1,
        deaths: 1,
        checkpoints: 1,
        failed_syncs: 1,
        power_losses: 1,
        ..NONE
    };

    /// A fall back and a sync that fails, in either order, with one writer there. Two commits: replay puts the
    /// second somewhere else, and the checkpoint it fell back from has a page where the session's tree has none.
    const ATTACHED_AND_A_FALL_BACK: Staging =
        Staging { commits: 2, values: 1, checkpoints: 2, failed_syncs: 1, ..FALL_BACK };

    /// Values staged inside a write, a sync that fails while one holds the lock, and a power loss after it.
    const IN_WRITE: Staging =
        Staging { commits: 1, values: 2, reads: 1, failed_syncs: 1, power_losses: 1, in_write: true, ..NONE };

    fn without(rule: impl FnOnce(&mut Protocol), bounds: Staging) -> Staging {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Staging { protocol, ..bounds }
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn replay_never_allocates_over_a_value() {
        let report = check(&REPLAY)
            .sometimes("replay allocates around a named extent", holds::replay_allocates_around_a_named_extent)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .sometimes("a value spans a checkpoint", holds::a_value_spans_a_checkpoint)
            .sometimes("a dead writer's extent is used again", holds::a_dead_writers_extent_is_used_again)
            .sometimes(
                "an extent leased at a power loss is used again",
                holds::an_extent_leased_at_a_power_loss_is_used_again,
            )
            .sometimes("one tail is replayed twice", holds::one_tail_is_replayed_twice)
            .run();
        report.assert_holds();
        eprintln!("staging: replay: {} states, depth {}", report.states, report.depth);
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn a_fall_back_finds_every_value_a_replayed_commit_reads() {
        let report = check(&FALL_BACK)
            .sometimes("recovery falls back", holds::recovery_falls_back)
            .sometimes("a freed extent is used again", holds::a_freed_extent_is_used_again)
            .sometimes(
                "recovery falls back after a freed extent is used again",
                holds::recovery_falls_back_after_a_freed_extent_is_used_again,
            )
            .sometimes("replay reads a value", holds::replay_reads_a_value)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .sometimes(
                "a value is deleted while a checkpoint is taken",
                holds::a_value_is_deleted_while_a_checkpoint_is_taken,
            )
            .run();
        report.assert_holds();
        eprintln!("staging: fall back: {} states, depth {}", report.states, report.depth);
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn a_recovery_after_a_fall_back_finds_them_too() {
        let report = check(&FALL_BACK_TWICE)
            .sometimes("recovery falls back", holds::recovery_falls_back)
            .sometimes(
                "a checkpoint fallen back from is taken after all",
                holds::a_checkpoint_fallen_back_from_is_taken_after_all,
            )
            .sometimes("one tail is replayed twice", holds::one_tail_is_replayed_twice)
            .sometimes("replay reads a value", holds::replay_reads_a_value)
            .run();
        report.assert_holds();
        eprintln!("staging: fall back twice: {} states, depth {}", report.states, report.depth);
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn a_recovery_with_writers_attached_gives_out_nothing_they_are_filling() {
        let report = check(&ATTACHED)
            .sometimes("a recovery begins under a writer", holds::a_recovery_begins_under_a_writer)
            .sometimes("a writer fills during a recovery", holds::a_writer_fills_during_a_recovery)
            .sometimes("replay allocates around a lease", holds::replay_allocates_around_a_lease)
            .sometimes("a link is lost with a failed sync", holds::a_link_is_lost_with_a_failed_sync)
            .sometimes("an expired writer's extent is used again", holds::an_expired_writers_extent_is_used_again)
            .sometimes("the power goes after a failed sync", holds::the_power_goes_after_a_failed_sync)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .run();
        report.assert_holds();
        eprintln!("staging: attached: {} states, depth {}", report.states, report.depth);
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn a_value_staged_inside_a_write_is_linked_only_where_it_is_on_the_disk() {
        // A sync that fails while the write holds the lock, and marks what it filled clean or not, and a power loss
        // after; a commit that reads the value, and one beside it.
        let larger = Staging { checkpoints: 1, deaths: 1, deletes: 1, ..IN_WRITE };
        let report = check(&larger).run();
        report.assert_holds();
        eprintln!("staging: in a write, with a checkpoint: {} states, depth {}", report.states, report.depth);
        let report = check(&IN_WRITE)
            .sometimes("a recovery waits for a write", holds::a_recovery_waits_for_a_write)
            .sometimes("a write is refused before its link", holds::a_write_is_refused_before_its_link)
            .sometimes("the power goes after a failed sync", holds::the_power_goes_after_a_failed_sync)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .run();
        report.assert_holds();
        eprintln!("staging: in a write: {} states, depth {}", report.states, report.depth);
    }

    /// A sync fails while a write holds the lock across a value it filled and has not synced, and marks it clean
    /// though it is not on the disk. The write's sync returns having written nothing, and with no second look at the
    /// flag its link is appended; the recovery that waited replays it, and after a power loss the value is not there.
    #[test]
    fn a_write_that_looks_at_the_flag_only_as_it_begins_links_a_value_a_power_loss_takes_away() {
        let model = without(|rules| rules.a_write_looks_at_the_flag_again_before_its_link = false, IN_WRITE);
        let found = broken(&Staging { commits: 0, reads: 0, ..model });
        assert!(found == "a linked value has its bytes" || found == "a commit reads what was linked", "{found}");
    }

    // holds: replay.spares-staged-extents
    #[test]
    fn a_recovery_with_a_writer_attached_after_a_fall_back_stands_where_the_session_does() {
        let report = check(&ATTACHED_AND_A_FALL_BACK)
            .sometimes("recovery falls back", holds::recovery_falls_back)
            .sometimes(
                "a recovery under a writer passes over a checkpoint that verifies",
                holds::a_recovery_under_a_writer_passes_over_a_checkpoint_that_verifies,
            )
            .sometimes(
                "a recovery under a writer finds its own checkpoint does not verify",
                holds::a_recovery_under_a_writer_finds_its_own_checkpoint_does_not_verify,
            )
            .sometimes("a writer fills during a recovery", holds::a_writer_fills_during_a_recovery)
            .sometimes("the power goes after a failed sync", holds::the_power_goes_after_a_failed_sync)
            .sometimes(
                "recovery falls back after a freed extent is used again",
                holds::recovery_falls_back_after_a_freed_extent_is_used_again,
            )
            .sometimes("replay reads a value", holds::replay_reads_a_value)
            .run();
        report.assert_holds();
        eprintln!("staging: attached, and a fall back: {} states, depth {}", report.states, report.depth);
    }

    /// The same with two writers and one commit. It holds, at 44,762,803 states, depth 29, and 10.7 GB at its peak,
    /// in ten minutes built for release: the nightly's long job runs it (`cargo test -p hardwood-models --
    /// --ignored`). A failed sync that may mark clean what it did not drop (any extent dropped, marked clean or
    /// neither) took it from 26,777,469. Its cap of 55,000,000 is under what a runner's 16 GB holds, at about 240
    /// bytes a state, and above the states there are, so that growth past it is told as unfinished and not as the
    /// runner's memory running out.
    #[test]
    #[ignore = "10.7 GB and some minutes"]
    fn a_recovery_with_two_writers_attached_and_a_fall_back_gives_out_nothing_they_are_filling() {
        let model = Staging { commits: 1, values: 2, ..ATTACHED_AND_A_FALL_BACK };
        let report = check(&model)
            .limit(55_000_000)
            .sometimes("recovery falls back", holds::recovery_falls_back)
            .sometimes("a recovery begins under a writer", holds::a_recovery_begins_under_a_writer)
            .sometimes("the power goes after a failed sync", holds::the_power_goes_after_a_failed_sync)
            .sometimes("replay reads a value", holds::replay_reads_a_value)
            .run();
        report.assert_holds();
        eprintln!("staging: two attached, and a fall back: {} states, depth {}", report.states, report.depth);
    }

    /// The states visited are exactly the states there are, each made the one that stands for it. A part of the
    /// state that names an extent or a writer and is left out of the renaming fails this.
    ///
    /// Four sets of bounds, small enough to visit unreduced, that between them fill every such part: two
    /// writers, a death and a lease lost with the power in one; a read, a delete and a checkpoint whose sync lies
    /// in another; a recovery with both writers there, and an extent one of them lets go of, in the third; and a
    /// sync that fails while a write holds the writer, the recovery waiting with what it dropped, in the fourth,
    /// which is held to reach it. And a protocol that breaks, whose broken states have to be stood for too.
    #[test]
    fn the_states_visited_stand_for_every_state_there_is_and_for_no_other() {
        let writers = Staging { commits: 1, values: 2, deaths: 1, power_losses: 1, ..NONE };
        let checkpoints = Staging { commits: 1, values: 1, reads: 1, deletes: 1, ..NONE };
        let checkpoints = Staging { checkpoints: 2, lying_syncs: 1, power_losses: 1, ..checkpoints };
        let attached = Staging { commits: 1, values: 2, failed_syncs: 1, ..NONE };
        let waiting = Staging { commits: 1, values: 1, failed_syncs: 1, in_write: true, ..NONE };
        let broken = without(|rules| rules.allocator_honours_leases = false, writers);
        let models = [(writers, false), (checkpoints, false), (attached, false), (waiting, true), (broken, false)];
        for (model, waits) in models {
            let (each, one) = (reached(&model, false), reached(&model, true));
            if waits {
                let dropped = each.iter().any(|state| state.system.dropped_waiting != 0);
                assert!(dropped, "a recovery waits with what a failed sync dropped");
            }
            eprintln!("staging: {} states, {} visited for them", each.len(), one.len());
            assert!(one.len() * 4 < each.len(), "{} for {}", one.len(), each.len());
            let stood: HashSet<_> = each.into_iter().map(|state| model.canonical(state)).collect();
            assert!(stood == one, "the states visited are not the ones that stand for the states there are");
        }
    }

    #[test]
    fn replay_that_keeps_nothing_back_puts_a_commit_over_a_value() {
        let model = without(|rules| rules.named_ahead_withheld = false, Staging { power_losses: 1, ..REPLAY });
        assert_eq!(broken(&Staging { deaths: 0, deletes: 0, ..model }), "no extent is given twice");
    }

    #[test]
    fn an_allocator_that_ignores_leases_gives_a_value_s_extent_to_a_commit() {
        let model = without(|rules| rules.allocator_honours_leases = false, Staging { power_losses: 0, ..REPLAY });
        assert_eq!(broken(&Staging { deaths: 0, deletes: 0, ..model }), "no extent is given twice");
    }

    #[test]
    fn a_value_linked_before_its_bytes_are_synced_is_linked_to_nothing() {
        let model = without(|rules| rules.fill_synced_before_link = false, Staging { power_losses: 1, ..REPLAY });
        assert_eq!(broken(&Staging { deaths: 0, deletes: 0, ..model }), "a linked value has its bytes");
    }

    /// With no checkpoint at all, and no commit that reads a value: the delete is lost with the power, the link
    /// before it is not, and the value's extent holds another's bytes.
    #[test]
    fn an_extent_given_out_as_soon_as_it_is_freed_is_overwritten_under_a_link_still_in_the_journal() {
        let model = without(|rules| rules.freed_extents_wait = Wait::Not, REPLAY);
        let model = Staging { deaths: 0, checkpoints: 0, power_losses: 1, ..model };
        assert_eq!(broken(&model), "a linked value has its bytes");
    }

    /// The checkpoint that holds the delete is the one whose sync lied, recovery starts from the one before it, and
    /// the commit it replays reads the extent after it was given out again.
    #[test]
    fn an_extent_given_out_after_one_checkpoint_is_overwritten_under_a_commit_a_fall_back_replays() {
        let model = without(|rules| rules.freed_extents_wait = Wait::ForACheckpoint, FALL_BACK);
        assert_eq!(broken(&model), "a commit reads what was linked");
    }

    /// What the second checkpoint is for: with no commit that reads a value's bytes, one is enough. The delete is
    /// synced with the checkpoint's record, so every recovery replays it, and nothing reads the extent before then.
    #[test]
    fn one_checkpoint_is_enough_where_no_commit_reads_a_value() {
        let model = without(|rules| rules.freed_extents_wait = Wait::ForACheckpoint, FALL_BACK);
        let report = check(&Staging { reads: 0, ..model })
            .sometimes(
                "recovery falls back after a freed extent is used again",
                holds::recovery_falls_back_after_a_freed_extent_is_used_again,
            )
            .run();
        report.assert_holds();
        eprintln!("staging: one checkpoint, no reads: {} states, depth {}", report.states, report.depth);
    }

    /// The value is deleted after the checkpoint's commit is noted and before its record is appended. The
    /// checkpoint's tree still links it, and a fall back to that checkpoint replays a read of it.
    #[test]
    fn a_checkpoint_counted_for_what_was_freed_while_it_was_taken_lets_its_own_value_be_overwritten() {
        let model = without(|rules| rules.counted_from_the_checkpoint_s_commit = false, FALL_BACK);
        assert_eq!(broken(&model), "a commit reads what was linked");
    }

    /// The extent was given out again before the crash, and the link that took it is in the journal. A recovery
    /// that falls back and does not count the checkpoint it fell back from still has the extent waiting.
    #[test]
    fn a_fall_back_that_forgets_the_newest_checkpoint_links_a_value_into_an_extent_still_waiting() {
        let model = without(|rules| rules.recovery_counts_every_checkpoint_recorded = false, FALL_BACK);
        assert_eq!(broken(&model), "no extent is given twice");
    }

    /// The writer was part-way through its value when the sync failed, and is told nothing until it next wants
    /// the writer lock. A recovery that reads no leases, as one after a crash reads none, gives its extent to a
    /// commit, and the writer fills it.
    #[test]
    fn a_recovery_that_drops_the_leases_of_the_attached_has_a_writer_fill_a_commit_s_page() {
        let model = without(|rules| rules.a_recovery_keeps_the_leases_of_the_attached = false, ATTACHED);
        let model = Staging { deletes: 0, deaths: 0, checkpoints: 0, power_losses: 0, ..model };
        assert_eq!(broken(&model), "no writer fills an extent it holds no lease on");
        let harm = Check::new(&model)
            .may_end(|state| holds::at_rest(state) || holds::refused(state))
            .always("a page is where its commit put it", holds::a_page_is_where_its_commit_put_it)
            .run();
        assert!(
            matches!(harm.finding, Finding::Broken { property: "a page is where its commit put it", .. }),
            "{harm}"
        );
    }

    /// Recovery fell back, and replay put the second commit's page somewhere else. The checkpoint it fell back
    /// from is still the newest the journal records, the extent that checkpoint has the page in is free, and a
    /// writer leases it. Then a sync fails. The first page was written again by replay, the second is still where
    /// the checkpoint has it, so the checkpoint verifies now; a recovery that chooses again takes it, and holds
    /// as a page the extent the writer is about to fill.
    #[test]
    fn a_recovery_with_a_writer_attached_that_chooses_its_checkpoint_again_takes_back_a_leased_extent() {
        let model = without(
            |rules| rules.a_recovery_with_the_attached_takes_none_newer_than_the_session_s = false,
            ATTACHED_AND_A_FALL_BACK,
        );
        assert_eq!(broken(&model), "a page is where its commit put it");
    }

    /// The checkpoint before the newest covers one checkpoint that does not verify, and not two in a row.
    #[test]
    fn two_checkpoints_in_a_row_whose_syncs_lied_are_refused() {
        let model = Staging { commits: 2, checkpoints: 2, lying_syncs: 2, power_losses: 1, ..NONE };
        assert_eq!(broken(&model), "recovery never refuses");
    }
}
