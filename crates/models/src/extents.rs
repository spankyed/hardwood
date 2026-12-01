//! Big values under replay: an extent a staged value has reserved is never given to anything else.
//!
//! `docs/design.md` stages a big value so that its bytes never enter the journal: reserve its extents in a small
//! journaled commit, fill and sync them outside the writer lock, link them to their key in a second journaled
//! commit. An ordinary commit's record names no pages: replay runs it through the normal write path, which
//! allocates again and may choose differently. So replay must be kept off every extent a record still ahead of it
//! names, or it writes pages over a value's bytes.
//!
//! The model is a data file of a few extents, a journal of four kinds of record (an ordinary commit, a
//! reservation, the freeing of a dead writer's reservation, a link), a checkpoint that holds the allocation as of
//! some commit, value writers that can die at any step, and a power loss followed by replay, in which every choice
//! of extent an ordinary commit could be given is tried.
//!
//! What it leaves out: what a page holds, extents of more than one unit, and the journal's and the checkpoint's own
//! protocols, which are `commit.rs` and `checkpoint.rs`.

use crate::explore::Model;

/// Which extents replay may give to an ordinary commit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Replay {
    /// Any that is free when the commit is replayed.
    AnyFree,
    /// Any that is free, after every extent the tail names has been marked reserved once, before replay starts.
    ReservedOnce,
    /// Any that is free and that no record anywhere in the tail names.
    NamedAnywhere,
    /// Any that is free and that no record still to be replayed names. An extent a record ahead names is taken
    /// only by that record.
    NamedAhead,
}

/// When a reservation that was never linked is freed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reclaim {
    /// At the next checkpoint, whoever holds it.
    AtCheckpoint,
    /// When its writer is dead: by a commit of its own while other processes live, and by recovery, which runs
    /// only when none does.
    OfTheDead,
}

/// The rules. [`Protocol::DESIGN`] is the design.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// Which extents replay may give to an ordinary commit.
    pub replay: Replay,
    /// When an unlinked reservation is freed.
    pub reclaim: Reclaim,
    /// A value's extents are synced before the commit that links them.
    pub fill_synced_before_link: bool,
}

impl Protocol {
    /// The design.
    pub const DESIGN: Protocol =
        Protocol { replay: Replay::NamedAhead, reclaim: Reclaim::OfTheDead, fill_synced_before_link: true };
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
    /// Value writers that die mid-value while other processes live.
    pub deaths: u8,
    /// Checkpoints taken.
    pub checkpoints: u8,
    /// Power losses.
    pub power_losses: u8,
}

/// How many extents the data file has.
pub const EXTENTS: usize = 3;

/// What the allocator holds an extent as.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Held {
    Free,
    /// By an ordinary commit's pages.
    Page,
    /// Reserved for a value: which one.
    Reserved(u8),
    Linked(u8),
}

/// What bytes an extent holds.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Bytes {
    Nothing,
    Page,
    /// A value's: which one.
    Value(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Record {
    /// An ordinary commit, which takes one extent wherever the allocator gives it one.
    Commit,
    Reserve {
        extent: u8,
        value: u8,
    },
    /// The freeing of a reservation whose writer died.
    Unreserve {
        extent: u8,
    },
    Link {
        extent: u8,
        value: u8,
    },
}

impl Record {
    fn names(self) -> Option<u8> {
        match self {
            Record::Commit => None,
            Record::Reserve { extent, .. } | Record::Unreserve { extent } | Record::Link { extent, .. } => Some(extent),
        }
    }
}

/// A process writing a value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    /// Has reserved `extent` for `value`; `filled` and `synced` say how far its bytes have got.
    Staging {
        extent: u8,
        value: u8,
        filled: bool,
        synced: bool,
        linked: bool,
    },
    Dead {
        extent: u8,
    },
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// An ordinary commit is given this extent.
    Commit(u8),
    /// A writer reserves this extent for a new value, in a journaled commit.
    Reserve(usize, u8),
    /// It writes the value's bytes into the extent, outside the writer lock.
    Fill(usize),
    /// It syncs them.
    SyncFill(usize),
    /// It links the extent to its key, in a journaled commit.
    Link(usize),
    /// It is done with the value.
    Done(usize),
    /// It dies.
    Dies(usize),
    /// A writer frees the reservation of this extent, whose writer is dead, in a journaled commit.
    Unreserve(u8),
    /// The journal is synced.
    SyncJournal,
    /// A checkpoint is taken.
    Checkpoint,
    /// The power goes, and this many records of the journal are on disk.
    PowerLoss(u8),
    /// Recovery marks what the tail names, as the protocol has it.
    Prepare,
    /// Recovery replays the next record; for an ordinary commit, giving it this extent.
    Replay(Option<u8>),
    /// Recovery frees what was reserved and never linked, takes its checkpoint and opens.
    Open,
}

/// Where recovery is.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Recovering {
    prepared: bool,
    /// Records replayed.
    done: usize,
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    /// The allocation as of the newest commit.
    held: [Held; EXTENTS],
    /// The allocation the checkpoint holds.
    checkpoint: [Held; EXTENTS],
    bytes: [Bytes; EXTENTS],
    bytes_disk: [Bytes; EXTENTS],
    /// The records since the checkpoint, and how many of them are synced.
    journal: Vec<Record>,
    synced: u8,
    writers: [Writer; 2],
    recovery: Option<Recovering>,
    /// A record found its extent given to something else, or bytes were written where they were not theirs.
    clobbered: bool,
    commits: u8,
    values: u8,
    deaths: u8,
    checkpoints: u8,
    power_losses: u8,
    /// What has happened, for the checks that it did.
    seen: Seen,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
struct Seen {
    /// Replay gave an extent to a commit while another extent was withheld from it.
    replayed_around: bool,
    /// Replay linked a value.
    replay_linked: bool,
    /// Replay linked a value whose reservation the checkpoint held.
    spanned_checkpoint: bool,
    /// Recovery freed a reservation that was never linked.
    orphan_freed: bool,
    /// A dead writer's reservation was freed with other processes alive.
    unreserved: bool,
    /// One tail reserved the same extent twice.
    reserved_twice: bool,
}

impl Staging {
    /// The extents replay keeps an ordinary commit off, a bit each.
    fn withheld(&self, state: &State) -> u8 {
        let named = |records: &[Record]| {
            records.iter().filter_map(|record| record.names()).fold(0, |all, extent| all | 1 << extent)
        };
        match (&state.recovery, self.protocol.replay) {
            (Some(_), Replay::NamedAnywhere) => named(&state.journal),
            (Some(recovery), Replay::NamedAhead) => named(&state.journal[recovery.done..]),
            _ => 0,
        }
    }

    /// The extents an ordinary commit or a reservation may be given.
    fn free(&self, state: &State) -> impl Iterator<Item = u8> {
        let (held, withheld) = (state.held, self.withheld(state));
        (0..EXTENTS as u8)
            .filter(move |&extent| held[usize::from(extent)] == Held::Free && withheld & (1 << extent) == 0)
    }

    fn commit(state: &mut State, extent: u8) {
        state.held[usize::from(extent)] = Held::Page;
        // The pages go where the allocator said, over whatever bytes are there.
        state.bytes[usize::from(extent)] = Bytes::Page;
    }

    fn replay(&self, state: &mut State, record: Record, given: Option<u8>) {
        let held = |state: &State, extent: u8| state.held[usize::from(extent)];
        match record {
            Record::Commit => {
                let extent = given.expect("a commit is given an extent");
                // Whether a free extent was kept from it.
                let withheld = self.withheld(state);
                state.seen.replayed_around |=
                    (0..EXTENTS).any(|at| state.held[at] == Held::Free && withheld & (1 << at) != 0);
                Self::commit(state, extent);
            }
            Record::Reserve { extent, value } => match held(state, extent) {
                Held::Free | Held::Reserved(_) => state.held[usize::from(extent)] = Held::Reserved(value),
                Held::Page | Held::Linked(_) => state.clobbered = true,
            },
            Record::Unreserve { extent } => match held(state, extent) {
                Held::Reserved(_) => state.held[usize::from(extent)] = Held::Free,
                _ => state.clobbered = true,
            },
            Record::Link { extent, value } => match held(state, extent) {
                Held::Reserved(reserved) if reserved == value => {
                    state.seen.replay_linked = true;
                    state.seen.spanned_checkpoint |= state.checkpoint[usize::from(extent)] == Held::Reserved(value);
                    state.held[usize::from(extent)] = Held::Linked(value);
                }
                _ => state.clobbered = true,
            },
        }
    }
}

impl Model for Staging {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            held: [Held::Free; EXTENTS],
            checkpoint: [Held::Free; EXTENTS],
            bytes: [Bytes::Nothing; EXTENTS],
            bytes_disk: [Bytes::Nothing; EXTENTS],
            journal: Vec::new(),
            synced: 0,
            writers: [Writer::Idle; 2],
            recovery: None,
            clobbered: false,
            commits: 0,
            values: 0,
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
        if state.power_losses < self.power_losses && state.recovery.is_none() {
            actions.extend((state.synced..=state.journal.len() as u8).map(Action::PowerLoss));
        }
        if let Some(recovery) = &state.recovery {
            match state.journal.get(recovery.done) {
                _ if !recovery.prepared => actions.push(Action::Prepare),
                Some(Record::Commit) => actions.extend(self.free(state).map(|extent| Action::Replay(Some(extent)))),
                Some(_) => actions.push(Action::Replay(None)),
                None => actions.push(Action::Open),
            }
            return actions;
        }

        if state.commits < self.commits {
            actions.extend(self.free(state).map(Action::Commit));
        }
        for (who, writer) in state.writers.iter().enumerate() {
            match *writer {
                Writer::Idle if state.values < self.values => {
                    actions.extend(self.free(state).map(|extent| Action::Reserve(who, extent)));
                }
                Writer::Idle | Writer::Dead { .. } => {}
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
        if self.protocol.reclaim == Reclaim::OfTheDead {
            for writer in &state.writers {
                if let Writer::Dead { extent } = *writer {
                    actions.push(Action::Unreserve(extent));
                }
            }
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
            Action::Reserve(who, extent) => {
                let value = state.values;
                state.values += 1;
                state.held[usize::from(extent)] = Held::Reserved(value);
                state.seen.reserved_twice |= state
                    .journal
                    .iter()
                    .any(|record| matches!(record, Record::Reserve { extent: earlier, .. } if *earlier == extent));
                state.journal.push(Record::Reserve { extent, value });
                state.writers[who] = Writer::Staging { extent, value, filled: false, synced: false, linked: false };
            }
            Action::Fill(who) => {
                let Writer::Staging { extent, value, synced, linked, .. } = state.writers[who] else { wrong(&state) };
                // Its bytes go into the extent it reserved, whatever the allocator has since done with it.
                let its_own = matches!(state.held[usize::from(extent)], Held::Reserved(held) | Held::Linked(held) if held == value);
                state.clobbered |= !its_own;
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
                state.clobbered |= state.held[usize::from(extent)] != Held::Reserved(value);
                state.held[usize::from(extent)] = Held::Linked(value);
                state.journal.push(Record::Link { extent, value });
                state.writers[who] = Writer::Staging { extent, value, filled: true, synced, linked: true };
            }
            Action::Done(who) => state.writers[who] = Writer::Idle,
            Action::Dies(who) => {
                let Writer::Staging { extent, .. } = state.writers[who] else { wrong(&state) };
                state.deaths += 1;
                state.writers[who] = Writer::Dead { extent };
            }
            Action::Unreserve(extent) => {
                state.seen.unreserved = true;
                if matches!(state.held[usize::from(extent)], Held::Reserved(_)) {
                    state.held[usize::from(extent)] = Held::Free;
                    state.journal.push(Record::Unreserve { extent });
                }
                for writer in &mut state.writers {
                    if *writer == (Writer::Dead { extent }) {
                        *writer = Writer::Idle;
                    }
                }
            }
            Action::SyncJournal => state.synced = state.journal.len() as u8,
            Action::Checkpoint => {
                state.checkpoints += 1;
                if self.protocol.reclaim == Reclaim::AtCheckpoint {
                    for held in &mut state.held {
                        if matches!(held, Held::Reserved(_)) {
                            *held = Held::Free;
                        }
                    }
                }
                // The journal and the data file are synced, the allocation as of now is the checkpoint's, and the
                // journal before it is deleted.
                state.checkpoint = state.held;
                state.bytes_disk = state.bytes;
                state.journal.clear();
                state.synced = 0;
            }
            Action::PowerLoss(survive) => {
                state.power_losses += 1;
                state.journal.truncate(usize::from(survive));
                state.synced = survive;
                // The page cache is gone: an extent holds what was synced into it, and the allocation is the
                // checkpoint's until the tail is replayed.
                state.bytes = state.bytes_disk;
                state.held = state.checkpoint;
                state.writers = [Writer::Idle; 2];
                state.recovery = Some(Recovering { prepared: false, done: 0 });
            }
            Action::Prepare => {
                let recovery = state.recovery.as_mut().expect("recovery is running");
                recovery.prepared = true;
                if self.protocol.replay == Replay::ReservedOnce {
                    for record in state.journal.clone() {
                        let (Record::Reserve { extent, value } | Record::Link { extent, value }) = record else {
                            continue;
                        };
                        if state.held[usize::from(extent)] == Held::Free {
                            state.held[usize::from(extent)] = Held::Reserved(value);
                        }
                    }
                }
            }
            Action::Replay(given) => {
                let done = state.recovery.as_ref().expect("recovery is running").done;
                let record = state.journal[done];
                self.replay(&mut state, record, given);
                state.recovery.as_mut().expect("recovery is running").done += 1;
            }
            Action::Open => {
                // No process outlived the crash, so nothing reserved and not linked has a writer.
                for held in &mut state.held {
                    if matches!(held, Held::Reserved(_)) {
                        *held = Held::Free;
                        state.seen.orphan_freed = true;
                    }
                }
                state.checkpoint = state.held;
                state.bytes_disk = state.bytes;
                state.journal.clear();
                state.synced = 0;
                state.recovery = None;
            }
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Bytes, Held, State, Writer};

    /// No record finds its extent given to something else, and no bytes are written into an extent that is not
    /// theirs.
    pub fn no_extent_is_given_twice(state: &State) -> bool {
        !state.clobbered
    }

    /// A linked value's extent holds that value's bytes, in the file as recovery or a reader finds it.
    pub fn a_linked_value_has_its_bytes(state: &State) -> bool {
        state.held.iter().zip(&state.bytes).all(|(held, bytes)| match held {
            Held::Linked(value) => *bytes == Bytes::Value(*value),
            _ => true,
        })
    }

    /// The database is open and no value is part-written by a live writer.
    pub fn at_rest(state: &State) -> bool {
        state.recovery.is_none() && state.writers.iter().all(|writer| !matches!(writer, Writer::Staging { .. }))
    }

    /// Replay gave a commit an extent while it was kept off another.
    pub fn replay_allocates_around_a_named_extent(state: &State) -> bool {
        state.seen.replayed_around
    }

    /// Replay linked a value.
    pub fn replay_links_a_value(state: &State) -> bool {
        state.seen.replay_linked
    }

    /// Replay linked a value whose reservation was made before the checkpoint.
    pub fn a_value_spans_a_checkpoint(state: &State) -> bool {
        state.seen.spanned_checkpoint
    }

    /// Recovery freed a reservation whose link never reached the disk.
    pub fn recovery_frees_an_orphan(state: &State) -> bool {
        state.seen.orphan_freed
    }

    /// A dead writer's reservation was freed while other processes lived.
    pub fn a_dead_writers_reservation_is_freed(state: &State) -> bool {
        state.seen.unreserved
    }

    /// An extent was reserved, freed and reserved again between two checkpoints, and replay went through all of it.
    pub fn replay_passes_an_extent_reserved_twice(state: &State) -> bool {
        state.seen.reserved_twice && state.seen.replay_linked
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Protocol, Reclaim, Replay, Staging};
    use crate::explore::{Check, Finding};

    fn check(model: &Staging) -> Check<'_, Staging> {
        Check::new(model)
            .may_end(|state| holds::at_rest(state) || !holds::no_extent_is_given_twice(state))
            .limit(6_000_000)
            .always("no extent is given twice", holds::no_extent_is_given_twice)
            .always("a linked value has its bytes", holds::a_linked_value_has_its_bytes)
    }

    /// The property a run broke, or what else it found.
    fn broken(model: &Staging) -> String {
        let report = check(model).run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("extents: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("extents:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Staging =
        Staging { protocol: Protocol::DESIGN, commits: 2, values: 2, deaths: 1, checkpoints: 1, power_losses: 1 };

    // holds: replay.spares-staged-extents
    #[test]
    fn replay_never_allocates_over_a_reserved_extent() {
        let report = check(&RUN)
            .sometimes("replay allocates around a named extent", holds::replay_allocates_around_a_named_extent)
            .sometimes("replay links a value", holds::replay_links_a_value)
            .sometimes("a value spans a checkpoint", holds::a_value_spans_a_checkpoint)
            .sometimes("recovery frees an orphan", holds::recovery_frees_an_orphan)
            .sometimes("a dead writer's reservation is freed", holds::a_dead_writers_reservation_is_freed)
            .sometimes("replay passes an extent reserved twice", holds::replay_passes_an_extent_reserved_twice)
            .run();
        report.assert_holds();
        eprintln!("extents: staged values: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn replay_that_reserves_nothing_first_allocates_over_a_value() {
        let protocol = Protocol { replay: Replay::AnyFree, ..Protocol::DESIGN };
        assert_eq!(broken(&Staging { protocol, deaths: 0, ..RUN }), "no extent is given twice");
    }

    #[test]
    fn reserving_once_before_replay_is_undone_by_a_freed_reservation() {
        let protocol = Protocol { replay: Replay::ReservedOnce, ..Protocol::DESIGN };
        assert_eq!(broken(&Staging { protocol, ..RUN }), "no extent is given twice");
    }

    #[test]
    fn keeping_replay_off_every_extent_the_tail_names_leaves_it_with_nowhere_to_put_a_commit() {
        let protocol = Protocol { replay: Replay::NamedAnywhere, ..Protocol::DESIGN };
        let report = check(&Staging { protocol, ..RUN }).run();
        // The commit was first given an extent a dead writer's reservation had been freed from. Replay has freed
        // it too, and may not use it.
        assert!(matches!(report.finding, Finding::Stuck { .. }), "{report}");
    }

    #[test]
    fn reserving_once_is_enough_when_no_reservation_is_ever_freed() {
        let protocol = Protocol { replay: Replay::ReservedOnce, ..Protocol::DESIGN };
        check(&Staging { protocol, deaths: 0, ..RUN }).run().assert_holds();
    }

    #[test]
    fn a_checkpoint_that_frees_every_unlinked_reservation_frees_one_being_filled() {
        let protocol = Protocol { reclaim: Reclaim::AtCheckpoint, ..Protocol::DESIGN };
        assert_eq!(broken(&Staging { protocol, deaths: 0, power_losses: 0, ..RUN }), "no extent is given twice");
    }

    #[test]
    fn a_value_linked_before_its_bytes_are_synced_is_linked_to_nothing() {
        let protocol = Protocol { fill_synced_before_link: false, ..Protocol::DESIGN };
        assert_eq!(broken(&Staging { protocol, deaths: 0, ..RUN }), "a linked value has its bytes");
    }
}
