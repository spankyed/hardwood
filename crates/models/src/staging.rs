//! Staged values under replay and under a fall back: an extent a value was written into is never given to anything
//! else, and what a commit reads there is what was linked.
//!
//! `docs/design.md` stages anything big so that its bytes never enter the journal: lease its extents, fill and
//! sync them outside the writer lock, link them to their key in one small journaled commit. Four things make that
//! safe, and they are what this models:
//!
//! - **A lease is in the lock file and nowhere else.** It is no part of the tree, the journal or a checkpoint. A
//!   writer that dies gives it up with its liveness lock, and after a crash the lock file is not read, so an extent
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
//!
//! An open takes no checkpoint, so the same tail can be replayed by one recovery after another, each choosing
//! afresh, with commits made in between. The model has two power losses for that.
//!
//! A checkpoint is two moves here: its commit is noted, and then the data file is synced and its record appended.
//! What is freed between the two is no part of it. The sync may lie, once: that is the fault the checkpoint before
//! the newest is kept for, and `journal.rs` has the rest of what a checkpoint is.
//!
//! What it leaves out: what a page holds beyond which commit wrote it, extents of more than one unit, a page that
//! is freed, a sync of a value's bytes or of the journal that lies, and the journal's own protocol.
//!
//! Which extent is which makes no difference, nor which writer, so one state is visited for all that differ only
//! in that ([`Model::canonical`]).

use crate::explore::Model;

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
    /// Power losses.
    pub power_losses: u8,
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
    Staging { extent: u8, value: u8, filled: bool, synced: bool, linked: bool },
}

/// A recovery under way.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Replaying {
    /// Records replayed or passed over, from the head of the journal.
    done: u8,
    /// It started from the checkpoint before the newest.
    fell_back: bool,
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
    /// Recovery replays the next record; for an ordinary commit, giving it this extent.
    Replay(Option<u8>),
    /// Recovery opens. It takes no checkpoint: the journal is as it was.
    Open,
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct State {
    held: [Held; EXTENTS],
    /// The two checkpoints the journal records: the one before the newest, and the newest.
    checkpoints: [Checkpoint; 2],
    /// A checkpoint begun and not yet recorded.
    noted: Option<Checkpoint>,
    /// The lock file: which extents are leased.
    leased: [bool; EXTENTS],
    bytes: [Bytes; EXTENTS],
    bytes_disk: [Bytes; EXTENTS],
    /// The records since the commit of the checkpoint before the newest, and how many of them are synced.
    journal: Vec<Record>,
    synced: u8,
    writers: [Writer; 2],
    recovery: Option<Replaying>,
    clobbered: bool,
    /// A commit read an extent that did not hold the value linked there.
    misread: bool,
    /// Neither checkpoint verified.
    refused: bool,
    commits: u8,
    values: u8,
    reads: u8,
    deletes: u8,
    deaths: u8,
    checkpoints_taken: u8,
    lying_syncs: u8,
    power_losses: u8,
    seen: Seen,
}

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
}

impl Checkpoint {
    /// The database as created: nothing held, nothing journaled.
    const EMPTY: Checkpoint = Checkpoint { held: [Held::Free; EXTENTS], at: 0, recorded: 0 };
}

impl State {
    fn stopped(&self) -> bool {
        self.clobbered || self.misread || self.refused
    }

    /// The extents written and not synced, a bit each.
    fn unsynced(&self) -> u8 {
        (0..EXTENTS).fold(0, |all, at| all | (u8::from(self.bytes[at] != self.bytes_disk[at]) << at))
    }

    /// This state with its extents renamed, `to[extent]` being an extent's new name, and its two writers the other
    /// way round if `swapped`.
    fn renamed(&self, to: [u8; EXTENTS], swapped: bool) -> State {
        fn placed<T: Copy>(of: [T; EXTENTS], to: [u8; EXTENTS]) -> [T; EXTENTS] {
            let mut placed = of;
            for (extent, each) in of.into_iter().enumerate() {
                placed[usize::from(to[extent])] = each;
            }
            placed
        }
        let bits = |of: u8| (0..EXTENTS).fold(0, |all, extent| all | (((of >> extent) & 1) << to[extent]));
        let name = |extent: u8| to[usize::from(extent)];
        let checkpoint = |of: Checkpoint| Checkpoint { held: placed(of.held, to), ..of };
        let writer = |of: Writer| match of {
            Writer::Idle => Writer::Idle,
            Writer::Staging { extent, value, filled, synced, linked } => {
                Writer::Staging { extent: name(extent), value, filled, synced, linked }
            }
        };
        let [first, second] = self.writers.map(writer);
        State {
            held: placed(self.held, to),
            checkpoints: self.checkpoints.map(checkpoint),
            noted: self.noted.map(checkpoint),
            leased: placed(self.leased, to),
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
            seen: Seen {
                abandoned: bits(self.seen.abandoned),
                orphaned: bits(self.seen.orphaned),
                freed: bits(self.seen.freed),
                ..self.seen
            },
            ..*self
        }
    }

    /// Every page the checkpoint's tree holds is on disk.
    fn verifies(&self, checkpoint: &Checkpoint) -> bool {
        checkpoint.held.iter().zip(&self.bytes_disk).all(|(held, on_disk)| match held {
            Held::Page(commit) => *on_disk == Bytes::Page(*commit),
            _ => true,
        })
    }
}

impl Staging {
    /// The extents replay keeps an ordinary commit off, a bit each: those a link still ahead names.
    fn withheld(&self, state: &State) -> u8 {
        match state.recovery {
            Some(Replaying { done, .. }) if self.protocol.named_ahead_withheld => {
                state.journal[usize::from(done)..].iter().fold(0, |all, record| {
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
    fn free(&self, state: &State) -> impl Iterator<Item = u8> {
        let (held, leased, withheld) = (state.held, state.leased, self.withheld(state));
        let honoured = self.protocol.allocator_honours_leases;
        (0..EXTENTS as u8).filter(move |&extent| {
            let at = usize::from(extent);
            held[at] == Held::Free && !(honoured && leased[at]) && withheld & (1 << extent) == 0
        })
    }

    fn commit(state: &mut State, commit: u8, extent: u8) {
        let at = usize::from(extent);
        state.clobbered |= state.held[at] != Held::Free || state.leased[at];
        state.held[at] = Held::Page(commit);
        // The page goes where the allocator said, over whatever bytes are there.
        state.bytes[at] = Bytes::Page(commit);
        state.seen.reused_after_death |= state.seen.orphaned & (1 << extent) != 0;
        state.seen.reused_after_power_loss |= state.seen.abandoned & (1 << extent) != 0;
        state.seen.freed_extent_reused |= state.seen.freed & (1 << extent) != 0;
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
    fn holding(&self, state: &State, index: u8, fell_back: bool) -> u8 {
        let [before, newest] = &state.checkpoints;
        let holds = |checkpoint: &Checkpoint| {
            index < if self.protocol.counted_from_the_checkpoint_s_commit { checkpoint.at } else { checkpoint.recorded }
        };
        let newest_counts = !fell_back || self.protocol.recovery_counts_every_checkpoint_recorded;
        u8::from(holds(before)) + u8::from(newest_counts && holds(newest))
    }
}

impl Model for Staging {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            held: [Held::Free; EXTENTS],
            checkpoints: [Checkpoint::EMPTY; 2],
            noted: None,
            leased: [false; EXTENTS],
            bytes: [Bytes::Nothing; EXTENTS],
            bytes_disk: [Bytes::Nothing; EXTENTS],
            journal: Vec::new(),
            synced: 0,
            writers: [Writer::Idle; 2],
            recovery: None,
            clobbered: false,
            misread: false,
            refused: false,
            commits: 0,
            values: 0,
            reads: 0,
            deletes: 0,
            deaths: 0,
            checkpoints_taken: 0,
            lying_syncs: 0,
            power_losses: 0,
            seen: Seen::default(),
        }]
    }

    /// Which extent is which and which writer is which make no difference to what can happen, so of the states
    /// that differ only in that, the least is visited for all.
    fn canonical(&self, state: State) -> State {
        const NAMES: [[u8; EXTENTS]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let renamed = NAMES.iter().flat_map(|to| [false, true].map(|swapped| state.renamed(*to, swapped)));
        renamed.min().expect("a state is one of its own renamings")
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        if state.stopped() {
            return actions;
        }
        if let Some(Replaying { done, .. }) = state.recovery {
            match state.journal.get(usize::from(done)) {
                Some(Record::Commit(_)) => {
                    actions.extend(self.free(state).map(|extent| Action::Replay(Some(extent))));
                }
                Some(_) => actions.push(Action::Replay(None)),
                None => actions.push(Action::Open),
            }
            return actions;
        }
        if state.power_losses < self.power_losses {
            // Any of what was written and not synced may have reached the disk, and any may not.
            let unsynced = state.unsynced();
            for journal in state.synced..=state.journal.len() as u8 {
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
        if state.commits < self.commits {
            actions.extend(self.free(state).map(Action::Commit));
        }
        for (who, writer) in state.writers.iter().enumerate() {
            match *writer {
                Writer::Idle if state.values < self.values => {
                    actions.extend(self.free(state).map(|extent| Action::Lease(who, extent)));
                }
                Writer::Idle => {}
                Writer::Staging { filled, synced, linked, .. } => {
                    if !filled {
                        actions.push(Action::Fill(who));
                    } else if !synced {
                        actions.push(Action::SyncFill(who));
                    }
                    let ready = if self.protocol.fill_synced_before_link { synced } else { filled };
                    if ready && !linked {
                        actions.push(Action::Link(who));
                    }
                    if synced && linked {
                        actions.push(Action::Done(who));
                    }
                    if !linked && state.deaths < self.deaths {
                        actions.push(Action::Dies(who));
                    }
                }
            }
        }
        let linked = || (0..EXTENTS as u8).filter(|&extent| matches!(state.held[usize::from(extent)], Held::Linked(_)));
        if state.reads < self.reads {
            actions.extend(linked().map(Action::Read));
        }
        if state.deletes < self.deletes {
            actions.extend(linked().map(Action::Delete));
        }
        if usize::from(state.synced) < state.journal.len() {
            actions.push(Action::SyncJournal);
        }
        match state.noted {
            // A checkpoint with no commit after the newest one's would be the newest one again.
            None => {
                let news = state.journal.len() > usize::from(state.checkpoints[1].at);
                if state.checkpoints_taken < self.checkpoints && news {
                    actions.push(Action::Note);
                }
            }
            Some(_) => {
                actions.push(Action::Record { synced: true });
                // With nothing to sync, a sync that lies is one that does not.
                if state.lying_syncs < self.lying_syncs && state.unsynced() != 0 {
                    actions.push(Action::Record { synced: false });
                }
            }
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        let wrong = |state: &State| -> ! { unreachable!("{action:?} in {state:?}") };
        match *action {
            Action::Commit(extent) => {
                let commit = state.commits;
                state.commits += 1;
                Self::commit(&mut state, commit, extent);
                state.journal.push(Record::Commit(commit));
            }
            Action::Lease(who, extent) => {
                let value = state.values;
                state.values += 1;
                state.clobbered |= state.leased[usize::from(extent)];
                state.leased[usize::from(extent)] = true;
                state.seen.freed_extent_reused |= state.seen.freed & (1 << extent) != 0;
                state.writers[who] = Writer::Staging { extent, value, filled: false, synced: false, linked: false };
            }
            Action::Fill(who) => {
                let Writer::Staging { extent, value, synced, linked, .. } = state.writers[who] else { wrong(&state) };
                state.bytes[usize::from(extent)] = Bytes::Value(value);
                state.writers[who] = Writer::Staging { extent, value, filled: true, synced, linked };
            }
            Action::SyncFill(who) => {
                let Writer::Staging { extent, value, linked, .. } = state.writers[who] else { wrong(&state) };
                state.bytes_disk[usize::from(extent)] = state.bytes[usize::from(extent)];
                state.writers[who] = Writer::Staging { extent, value, filled: true, synced: true, linked };
            }
            Action::Link(who) => {
                let Writer::Staging { extent, value, synced, .. } = state.writers[who] else { wrong(&state) };
                state.clobbered |= state.held[usize::from(extent)] != Held::Free;
                state.held[usize::from(extent)] = Held::Linked(value);
                state.leased[usize::from(extent)] = false;
                state.journal.push(Record::Link { extent, value });
                state.writers[who] = Writer::Staging { extent, value, filled: true, synced, linked: true };
            }
            Action::Done(who) => state.writers[who] = Writer::Idle,
            Action::Dies(who) => {
                let Writer::Staging { extent, .. } = state.writers[who] else { wrong(&state) };
                state.deaths += 1;
                // Its liveness lock is released, and its leases with it: no commit, no record.
                state.leased[usize::from(extent)] = false;
                state.seen.orphaned |= 1 << extent;
                state.writers[who] = Writer::Idle;
            }
            Action::Read(extent) => {
                let Held::Linked(value) = state.held[usize::from(extent)] else { wrong(&state) };
                state.reads += 1;
                state.misread |= state.bytes[usize::from(extent)] != Bytes::Value(value);
                state.journal.push(Record::Read { extent });
            }
            Action::Delete(extent) => {
                state.deletes += 1;
                state.held[usize::from(extent)] = self.freed(0);
                state.seen.freed |= 1 << extent;
                state.seen.freed_while_noted |= state.noted.is_some();
                state.journal.push(Record::Delete { extent });
            }
            Action::SyncJournal => state.synced = state.journal.len() as u8,
            Action::Note => {
                state.checkpoints_taken += 1;
                for writer in &state.writers {
                    if let Writer::Staging { value, linked: false, .. } = *writer {
                        state.seen.spanning |= 1 << value;
                    }
                }
                state.noted = Some(Checkpoint { held: state.held, at: state.journal.len() as u8, recorded: 0 });
            }
            Action::Record { synced } => {
                let Some(noted) = state.noted.take() else { wrong(&state) };
                if synced {
                    state.bytes_disk = state.bytes;
                } else {
                    state.lying_syncs += 1;
                }
                // The checkpoint's record is appended, and the journal synced with it.
                let recorded = state.journal.len() as u8;
                state.synced = recorded;
                // One more checkpoint holds what was freed at or before its commit: what its tree has as freed.
                for (held, then) in state.held.iter_mut().zip(&noted.held) {
                    if let Held::Freed(checkpoints) = *held {
                        let counts =
                            matches!(then, Held::Freed(_)) || !self.protocol.counted_from_the_checkpoint_s_commit;
                        if counts {
                            *held = self.freed(checkpoints + 1);
                        }
                    }
                }
                state.checkpoints = [state.checkpoints[1], Checkpoint { recorded, ..noted }];
                state.seen.passed_over = false;
                // The journal is trimmed to the commit of the checkpoint that is now the one before the newest.
                let trimmed = state.checkpoints[0].at;
                state.journal.drain(..usize::from(trimmed));
                for checkpoint in &mut state.checkpoints {
                    checkpoint.at -= trimmed;
                    checkpoint.recorded -= trimmed;
                }
                state.synced -= trimmed;
                state.seen.opened_at = state.seen.opened_at.saturating_sub(trimmed);
            }
            Action::PowerLoss { journal, extents } => {
                state.power_losses += 1;
                state.journal.truncate(usize::from(journal));
                state.synced = journal;
                for (extent, leased) in state.leased.iter().enumerate() {
                    state.seen.abandoned |= u8::from(*leased) << extent;
                }
                // The page cache and the lock file are gone: nothing is leased, and no checkpoint is under way.
                for at in 0..EXTENTS {
                    if extents & (1 << at) != 0 {
                        state.bytes_disk[at] = state.bytes[at];
                    }
                }
                state.bytes = state.bytes_disk;
                state.leased = [false; EXTENTS];
                state.writers = [Writer::Idle; 2];
                state.noted = None;
                // Recovery takes the newest checkpoint if its pages verify, and the one before it if they do not.
                let [before, newest] = state.checkpoints;
                let (from, fell_back) = if state.verifies(&newest) {
                    (newest, false)
                } else if state.verifies(&before) {
                    (before, true)
                } else {
                    state.refused = true;
                    return state;
                };
                state.seen.taken_after_all |= !fell_back && state.seen.passed_over;
                state.seen.passed_over |= fell_back;
                state.seen.fell_back |= fell_back;
                state.seen.fell_back_after_a_reuse |= fell_back && state.seen.freed_extent_reused;
                // The allocation is that checkpoint's until the tail is replayed. What its tree has as freed, it
                // holds itself, and so does the newest if recovery fell back and counts it.
                let more = 1 + u8::from(fell_back && self.protocol.recovery_counts_every_checkpoint_recorded);
                state.held = from.held.map(|held| match held {
                    Held::Freed(checkpoints) => self.freed(checkpoints + more),
                    held => held,
                });
                state.recovery = Some(Replaying { done: from.at, fell_back });
            }
            Action::Replay(given) => {
                let Some(Replaying { done, fell_back }) = state.recovery else { wrong(&state) };
                match state.journal[usize::from(done)] {
                    Record::Commit(commit) => {
                        let free_and_kept = (0..EXTENTS as u8).any(|extent| {
                            state.held[usize::from(extent)] == Held::Free && self.withheld(&state) & (1 << extent) != 0
                        });
                        state.seen.replayed_around |= free_and_kept;
                        let from = state.checkpoints[usize::from(!fell_back)].at;
                        state.seen.replayed_again |= from < state.seen.opened_at && done >= state.seen.opened_at;
                        Self::commit(&mut state, commit, given.expect("a commit is given an extent"));
                    }
                    Record::Link { extent, value } => {
                        state.clobbered |= state.held[usize::from(extent)] != Held::Free;
                        state.seen.replay_linked = true;
                        state.seen.spanned_checkpoint |= state.seen.spanning & (1 << value) != 0;
                        state.held[usize::from(extent)] = Held::Linked(value);
                    }
                    Record::Read { extent } => {
                        state.seen.replay_read = true;
                        match state.held[usize::from(extent)] {
                            Held::Linked(value) => {
                                state.misread |= state.bytes[usize::from(extent)] != Bytes::Value(value);
                            }
                            _ => state.clobbered = true,
                        }
                    }
                    Record::Delete { extent } => {
                        state.clobbered |= !matches!(state.held[usize::from(extent)], Held::Linked(_));
                        state.held[usize::from(extent)] = self.freed(self.holding(&state, done, fell_back));
                        state.seen.freed |= 1 << extent;
                    }
                }
                state.recovery = Some(Replaying { done: done + 1, fell_back });
            }
            Action::Open => {
                state.seen.opened_at = state.journal.len() as u8;
                state.recovery = None;
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Bytes, Held, State, Writer};

    /// No extent is given to two owners: a commit to a leased or held one, a link to one the tree already holds.
    pub fn no_extent_is_given_twice(state: &State) -> bool {
        !state.clobbered
    }

    /// Once the database is open, a linked value's extent holds that value's bytes.
    pub fn a_linked_value_has_its_bytes(state: &State) -> bool {
        state.recovery.is_some()
            || state.held.iter().zip(&state.bytes).all(|(held, bytes)| match held {
                Held::Linked(value) => *bytes == Bytes::Value(*value),
                _ => true,
            })
    }

    /// A commit that reads a linked value's bytes, the first time or when it is replayed, reads that value's.
    pub fn a_commit_reads_what_was_linked(state: &State) -> bool {
        !state.misread
    }

    /// Recovery never refuses the files a crash left.
    pub fn recovery_never_refuses(state: &State) -> bool {
        !state.refused
    }

    /// With no writer mid-value, nothing is leased: no lease outlives its writer.
    pub fn no_lease_outlives_its_writer(state: &State) -> bool {
        state.writers.iter().any(|writer| matches!(writer, Writer::Staging { linked: false, .. }))
            || state.leased.iter().all(|leased| !leased)
    }

    /// The database is open and no value is part-written by a live writer.
    pub fn at_rest(state: &State) -> bool {
        state.recovery.is_none() && state.writers.iter().all(|writer| !matches!(writer, Writer::Staging { .. }))
    }

    /// Something broke, and the run goes no further from there.
    pub fn stopped(state: &State) -> bool {
        state.stopped()
    }

    /// Replay gave a commit an extent while it was kept off a free one.
    pub fn replay_allocates_around_a_named_extent(state: &State) -> bool {
        state.seen.replayed_around
    }

    /// Replay linked a value.
    pub fn replay_links_a_value(state: &State) -> bool {
        state.seen.replay_linked
    }

    /// Replay linked a value whose lease was taken before the checkpoint.
    pub fn a_value_spans_a_checkpoint(state: &State) -> bool {
        state.seen.spanned_checkpoint
    }

    /// A commit took an extent a dead writer had leased, with no commit in between to free it.
    pub fn a_dead_writers_extent_is_used_again(state: &State) -> bool {
        state.seen.reused_after_death
    }

    /// A commit took an extent that was leased when the power went.
    pub fn an_extent_leased_at_a_power_loss_is_used_again(state: &State) -> bool {
        state.seen.reused_after_power_loss
    }

    /// A second recovery replayed, with records the first replayed, a commit made after the first opened.
    pub fn one_tail_is_replayed_twice(state: &State) -> bool {
        state.seen.replayed_again
    }

    /// An extent a delete freed was given out again.
    pub fn a_freed_extent_is_used_again(state: &State) -> bool {
        state.seen.freed_extent_reused
    }

    /// Recovery started from the checkpoint before the newest, because the newest did not verify.
    pub fn recovery_falls_back(state: &State) -> bool {
        state.seen.fell_back
    }

    /// Recovery fell back after an extent a delete freed had been given out again.
    pub fn recovery_falls_back_after_a_freed_extent_is_used_again(state: &State) -> bool {
        state.seen.fell_back_after_a_reuse
    }

    /// A recovery took the newest checkpoint after an earlier one had fallen back from it: what the sync lied
    /// about had reached the disk since.
    pub fn a_checkpoint_fallen_back_from_is_taken_after_all(state: &State) -> bool {
        state.seen.taken_after_all
    }

    /// Replay replayed a commit that reads a value's bytes.
    pub fn replay_reads_a_value(state: &State) -> bool {
        state.seen.replay_read
    }

    /// A value was deleted between a checkpoint's commit being noted and its record being appended.
    pub fn a_value_is_deleted_while_a_checkpoint_is_taken(state: &State) -> bool {
        state.seen.freed_while_noted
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
            .may_end(|state| holds::at_rest(state) || holds::stopped(state))
            .limit(40_000_000)
            .always("no extent is given twice", holds::no_extent_is_given_twice)
            .always("a linked value has its bytes", holds::a_linked_value_has_its_bytes)
            .always("a commit reads what was linked", holds::a_commit_reads_what_was_linked)
            .always("recovery never refuses", holds::recovery_never_refuses)
            .always("no lease outlives its writer", holds::no_lease_outlives_its_writer)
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
        power_losses: 0,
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

    /// The states visited are exactly the states there are, each made the one that stands for it. A part of the
    /// state that names an extent or a writer and is left out of the renaming fails this.
    ///
    /// Two sets of bounds, small enough to visit unreduced, that between them fill every such part: two writers,
    /// a death and a lease lost with the power in one; a read, a delete and a checkpoint whose sync lies in the
    /// other. And a protocol that breaks, whose broken states have to be stood for too.
    #[test]
    fn the_states_visited_stand_for_every_state_there_is_and_for_no_other() {
        let writers = Staging { commits: 1, values: 2, deaths: 1, power_losses: 1, ..NONE };
        let checkpoints = Staging { commits: 1, values: 1, reads: 1, deletes: 1, ..NONE };
        let checkpoints = Staging { checkpoints: 2, lying_syncs: 1, power_losses: 1, ..checkpoints };
        let broken = without(|rules| rules.allocator_honours_leases = false, writers);
        for model in [writers, checkpoints, broken] {
            let (each, one) = (reached(&model, false), reached(&model, true));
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

    /// The checkpoint before the newest covers one checkpoint that does not verify, and not two in a row.
    #[test]
    fn two_checkpoints_in_a_row_whose_syncs_lied_are_refused() {
        let model = Staging { commits: 2, checkpoints: 2, lying_syncs: 2, power_losses: 1, ..NONE };
        assert_eq!(broken(&model), "recovery never refuses");
    }
}
