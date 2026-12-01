//! Staged values under replay: an extent a value was written into is never given to anything else.
//!
//! `docs/design.md` stages anything big so that its bytes never enter the journal: lease its extents, fill and
//! sync them outside the writer lock, link them to their key in one small journaled commit. Three things make that
//! safe, and they are what this models:
//!
//! - **A lease is in the lock file and nowhere else.** It is no part of the tree, the journal or a checkpoint. A
//!   writer that dies gives it up with its liveness lock, and after a crash the lock file is not read, so an extent
//!   that was leased and never linked is simply free. No record reserves, and none has to free.
//! - **An ordinary commit's record names no pages.** Replay runs it through the normal write path, which allocates
//!   again and may choose differently. So replay keeps every extent that a link record still ahead of it names for
//!   that record.
//! - **A value's bytes are synced before the commit that links them.**
//!
//! An open takes no checkpoint, so the same tail can be replayed by one recovery after another, each choosing
//! afresh, with commits made in between. The model has two power losses for that.
//!
//! What it leaves out: what a page holds, extents of more than one unit, and the journal's own protocol, which is
//! `journal.rs`. The model has one checkpoint and no fall back to the one before, so a freed extent waits for one
//! checkpoint here, where the design holds it until the checkpoint before the newest.

use crate::explore::Model;

/// The rules. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// Replay gives an ordinary commit no extent that a link record still to be replayed names.
    pub named_ahead_withheld: bool,
    /// The allocator gives no commit and no other writer an extent that is leased.
    pub allocator_honours_leases: bool,
    /// A value's extents are synced before the commit that links them.
    pub fill_synced_before_link: bool,
    /// An extent a commit freed is not given out again until a checkpoint holds that commit.
    pub freed_extents_wait_for_a_checkpoint: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        named_ahead_withheld: true,
        allocator_honours_leases: true,
        fill_synced_before_link: true,
        freed_extents_wait_for_a_checkpoint: true,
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
    /// Linked values deleted.
    pub deletes: u8,
    /// Value writers that die mid-value while other processes live.
    pub deaths: u8,
    /// Checkpoints taken.
    pub checkpoints: u8,
    /// Power losses.
    pub power_losses: u8,
}

/// How many extents the data file has.
pub const EXTENTS: usize = 3;

/// What the tree holds an extent as. A lease is not here.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Held {
    Free,
    Page,
    Linked(u8),
    /// Freed by a commit no checkpoint holds yet.
    Freed,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Bytes {
    Nothing,
    Page,
    Value(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Record {
    /// An ordinary commit. Where its pages went is not recorded.
    Commit,
    Link {
        extent: u8,
        value: u8,
    },
    /// The delete of a linked value, which frees its extent.
    Delete {
        extent: u8,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    Staging { extent: u8, value: u8, filled: bool, synced: bool, linked: bool },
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
    /// The value linked in this extent is deleted, in a journaled commit.
    Delete(u8),
    /// The journal is synced.
    SyncJournal,
    /// A checkpoint is taken.
    Checkpoint,
    /// The power goes, and this many records of the journal are on disk.
    PowerLoss(u8),
    /// Recovery replays the next record; for an ordinary commit, giving it this extent.
    Replay(Option<u8>),
    /// Recovery opens. It takes no checkpoint: the journal is as it was.
    Open,
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    held: [Held; EXTENTS],
    checkpoint: [Held; EXTENTS],
    /// The lock file: which extents are leased.
    leased: [bool; EXTENTS],
    bytes: [Bytes; EXTENTS],
    bytes_disk: [Bytes; EXTENTS],
    /// The records since the checkpoint, and how many of them are synced.
    journal: Vec<Record>,
    synced: u8,
    writers: [Writer; 2],
    /// Records replayed, while recovery runs.
    recovery: Option<usize>,
    clobbered: bool,
    commits: u8,
    values: u8,
    deletes: u8,
    deaths: u8,
    checkpoints: u8,
    power_losses: u8,
    seen: Seen,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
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
}

impl Staging {
    /// The extents replay keeps an ordinary commit off, a bit each: those a link still ahead names.
    fn withheld(&self, state: &State) -> u8 {
        match state.recovery {
            Some(done) if self.protocol.named_ahead_withheld => state.journal[done..].iter().fold(0, |all, record| {
                all | match record {
                    Record::Link { extent, .. } => 1 << extent,
                    Record::Commit | Record::Delete { .. } => 0,
                }
            }),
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

    fn commit(state: &mut State, extent: u8) {
        let at = usize::from(extent);
        state.clobbered |= state.held[at] != Held::Free || state.leased[at];
        state.held[at] = Held::Page;
        // The pages go where the allocator said, over whatever bytes are there.
        state.bytes[at] = Bytes::Page;
        state.seen.reused_after_death |= state.seen.orphaned & (1 << extent) != 0;
        state.seen.reused_after_power_loss |= state.seen.abandoned & (1 << extent) != 0;
        state.seen.freed_extent_reused |= state.seen.freed & (1 << extent) != 0;
    }

    fn free_extent(&self, state: &mut State, extent: u8) {
        let waits = self.protocol.freed_extents_wait_for_a_checkpoint;
        state.held[usize::from(extent)] = if waits { Held::Freed } else { Held::Free };
        state.seen.freed |= 1 << extent;
    }
}

impl Model for Staging {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            held: [Held::Free; EXTENTS],
            checkpoint: [Held::Free; EXTENTS],
            leased: [false; EXTENTS],
            bytes: [Bytes::Nothing; EXTENTS],
            bytes_disk: [Bytes::Nothing; EXTENTS],
            journal: Vec::new(),
            synced: 0,
            writers: [Writer::Idle; 2],
            recovery: None,
            clobbered: false,
            commits: 0,
            values: 0,
            deletes: 0,
            deaths: 0,
            checkpoints: 0,
            power_losses: 0,
            seen: Seen::default(),
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        if state.clobbered {
            return actions;
        }
        if let Some(done) = state.recovery {
            match state.journal.get(done) {
                Some(Record::Commit) => actions.extend(self.free(state).map(|extent| Action::Replay(Some(extent)))),
                Some(_) => actions.push(Action::Replay(None)),
                None => actions.push(Action::Open),
            }
            return actions;
        }
        if state.power_losses < self.power_losses {
            actions.extend((state.synced..=state.journal.len() as u8).map(Action::PowerLoss));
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
        if state.deletes < self.deletes {
            let linked =
                (0..EXTENTS as u8).filter(|&extent| matches!(state.held[usize::from(extent)], Held::Linked(_)));
            actions.extend(linked.map(Action::Delete));
        }
        if usize::from(state.synced) < state.journal.len() {
            actions.push(Action::SyncJournal);
        }
        if state.checkpoints < self.checkpoints && !state.journal.is_empty() {
            actions.push(Action::Checkpoint);
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        let wrong = |state: &State| -> ! { unreachable!("{action:?} in {state:?}") };
        match *action {
            Action::Commit(extent) => {
                state.commits += 1;
                Self::commit(&mut state, extent);
                state.journal.push(Record::Commit);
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
            Action::Delete(extent) => {
                state.deletes += 1;
                self.free_extent(&mut state, extent);
                state.journal.push(Record::Delete { extent });
            }
            Action::SyncJournal => state.synced = state.journal.len() as u8,
            Action::Checkpoint => {
                state.checkpoints += 1;
                for writer in &state.writers {
                    if let Writer::Staging { value, linked: false, .. } = *writer {
                        state.seen.spanning |= 1 << value;
                    }
                }
                // What a commit before this checkpoint freed can be given out again.
                state.held.iter_mut().filter(|held| **held == Held::Freed).for_each(|held| *held = Held::Free);
                state.checkpoint = state.held;
                state.bytes_disk = state.bytes;
                state.journal.clear();
                state.synced = 0;
                state.seen.opened_at = 0;
            }
            Action::PowerLoss(survive) => {
                state.power_losses += 1;
                state.journal.truncate(usize::from(survive));
                state.synced = survive;
                for (extent, leased) in state.leased.iter().enumerate() {
                    state.seen.abandoned |= u8::from(*leased) << extent;
                }
                // The page cache and the lock file are gone: the allocation is the checkpoint's until the tail is
                // replayed, and nothing is leased.
                state.bytes = state.bytes_disk;
                state.held = state.checkpoint;
                state.leased = [false; EXTENTS];
                state.writers = [Writer::Idle; 2];
                state.recovery = Some(0);
            }
            Action::Replay(given) => {
                let done = state.recovery.expect("recovery is running");
                match state.journal[done] {
                    Record::Commit => {
                        let free_and_kept = (0..EXTENTS as u8).any(|extent| {
                            state.held[usize::from(extent)] == Held::Free && self.withheld(&state) & (1 << extent) != 0
                        });
                        state.seen.replayed_around |= free_and_kept;
                        state.seen.replayed_again |=
                            state.seen.opened_at > 0 && done >= usize::from(state.seen.opened_at);
                        Self::commit(&mut state, given.expect("a commit is given an extent"));
                    }
                    Record::Link { extent, value } => {
                        state.clobbered |= state.held[usize::from(extent)] != Held::Free;
                        state.seen.replay_linked = true;
                        state.seen.spanned_checkpoint |= state.seen.spanning & (1 << value) != 0;
                        state.held[usize::from(extent)] = Held::Linked(value);
                    }
                    Record::Delete { extent } => {
                        state.clobbered |= !matches!(state.held[usize::from(extent)], Held::Linked(_));
                        self.free_extent(&mut state, extent);
                    }
                }
                state.recovery = Some(done + 1);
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

    /// A linked value's extent holds that value's bytes.
    pub fn a_linked_value_has_its_bytes(state: &State) -> bool {
        state.held.iter().zip(&state.bytes).all(|(held, bytes)| match held {
            Held::Linked(value) => *bytes == Bytes::Value(*value),
            _ => true,
        })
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

    /// A second recovery replayed, with the first one's records, a commit made after the first opened.
    pub fn one_tail_is_replayed_twice(state: &State) -> bool {
        state.seen.replayed_again
    }

    /// An extent a delete freed was given out again.
    pub fn a_freed_extent_is_used_again(state: &State) -> bool {
        state.seen.freed_extent_reused
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Protocol, Staging};
    use crate::explore::{Check, Finding};

    fn check(model: &Staging) -> Check<'_, Staging> {
        Check::new(model)
            .may_end(|state| holds::at_rest(state) || !holds::no_extent_is_given_twice(state))
            .limit(12_000_000)
            .always("no extent is given twice", holds::no_extent_is_given_twice)
            .always("a linked value has its bytes", holds::a_linked_value_has_its_bytes)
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

    const RUN: Staging = Staging {
        protocol: Protocol::DESIGN,
        commits: 2,
        values: 2,
        deletes: 1,
        deaths: 1,
        checkpoints: 1,
        power_losses: 2,
    };

    // holds: replay.spares-staged-extents
    #[test]
    fn replay_never_allocates_over_a_value() {
        let report = check(&RUN)
            .sometimes("replay allocates around a named extent", holds::replay_allocates_around_a_named_extent)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .sometimes("a value spans a checkpoint", holds::a_value_spans_a_checkpoint)
            .sometimes("a dead writer's extent is used again", holds::a_dead_writers_extent_is_used_again)
            .sometimes(
                "an extent leased at a power loss is used again",
                holds::an_extent_leased_at_a_power_loss_is_used_again,
            )
            .sometimes("one tail is replayed twice", holds::one_tail_is_replayed_twice)
            .sometimes("a freed extent is used again", holds::a_freed_extent_is_used_again)
            .run();
        report.assert_holds();
        eprintln!("staging: staged values: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn replay_that_keeps_nothing_back_puts_a_commit_over_a_value() {
        let protocol = Protocol { named_ahead_withheld: false, ..Protocol::DESIGN };
        let model = Staging { protocol, deaths: 0, deletes: 0, power_losses: 1, ..RUN };
        assert_eq!(broken(&model), "no extent is given twice");
    }

    #[test]
    fn an_extent_given_out_as_soon_as_it_is_freed_is_overwritten_under_a_link_still_in_the_journal() {
        let protocol = Protocol { freed_extents_wait_for_a_checkpoint: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Staging { protocol, deaths: 0, power_losses: 1, ..RUN }), "a linked value has its bytes");
    }

    #[test]
    fn an_allocator_that_ignores_leases_gives_a_value_s_extent_to_a_commit() {
        let protocol = Protocol { allocator_honours_leases: false, ..Protocol::DESIGN };
        let model = Staging { protocol, deaths: 0, deletes: 0, power_losses: 0, ..RUN };
        assert_eq!(broken(&model), "no extent is given twice");
    }

    #[test]
    fn a_value_linked_before_its_bytes_are_synced_is_linked_to_nothing() {
        let protocol = Protocol { fill_synced_before_link: false, ..Protocol::DESIGN };
        let model = Staging { protocol, deaths: 0, deletes: 0, power_losses: 1, ..RUN };
        assert_eq!(broken(&model), "a linked value has its bytes");
    }
}
