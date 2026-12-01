//! When a page may be reused: the one rule of `docs/design.md`, Free space, with every holder it names.
//!
//! A commit frees the pages it replaced, and they wait in a queue keyed by that commit. The rule: an entry is
//! reusable once it is older than every holder, and the holders are the oldest unexpired reader, the oldest
//! checkpoint recovery may have to start from, and every retained root. The model keeps one number for all of it: reusing the entries of commits
//! up to `n` destroys every snapshot before `n`, and a holder of snapshot `s` can still read while `s` is not
//! before it.
//!
//! What it models step by step, because the order is the protocol:
//!
//! - **A reader starting**: load the committed sequence number, store it in its slot, check the number again. A
//!   writer that looked at the slots between the load and the store did not see this reader.
//! - **A writer**: mark the readers whose lease has run out, look at the holders once, reuse, commit.
//! - **A read**: read the bytes, then check its own slot. A reader marked expired returns nothing.
//!
//! What it leaves out: which pages a commit frees (it frees, at worst, a page every older snapshot needs), the
//! free-extent tree, and how a lease is timed (any reader behind the newest commit may be expired at any time).

use crate::explore::Model;

/// The rule and the two protocols around it, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A reader checks the committed sequence number again after storing its slot, and starts over if it moved.
    pub reader_rechecks: bool,
    /// A read checks its slot after it has read the bytes, not before.
    pub slot_checked_after_reading: bool,
    /// The writer marks a reader expired before it reuses anything that reader could read.
    pub expired_before_reuse: bool,
    /// The newest durable checkpoint is a holder.
    pub checkpoint_holds: bool,
    /// A retained root is a holder.
    pub retained_root_holds: bool,
    /// The readers are holders: the writer looks at the slots at all.
    pub readers_hold: bool,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        reader_rechecks: true,
        slot_checked_after_reading: true,
        expired_before_reuse: true,
        checkpoint_holds: true,
        retained_root_holds: true,
        readers_hold: true,
    };
}

/// A writer, a checkpointer and some readers over one database.
#[derive(Clone, Copy, Debug)]
pub struct Reclaiming {
    /// The rules in force.
    pub protocol: Protocol,
    /// How many readers: one or two.
    pub readers: usize,
    /// Commits made in the run.
    pub commits: u8,
    /// Readers the writer may expire in the run.
    pub expiries: u8,
}

/// A reader's slot in the lock file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Empty,
    /// The snapshot being read.
    Holding(u8),
    /// Marked by the writer: its pages may be reused.
    Expired,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Reader {
    Idle,
    /// Has loaded the committed sequence number.
    Loaded(u8),
    /// Has stored it in its slot.
    Stored(u8),
    /// Has a snapshot, and no read under way.
    Open(u8),
    /// Has read bytes of its snapshot: whether they were still that snapshot's.
    HasRead {
        snapshot: u8,
        intact: bool,
    },
    /// Has checked its slot before reading, which the design does not do.
    Checked(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Writer {
    Idle,
    /// Holds the writer lock, and is choosing whom to expire: a bit per reader chosen and not yet marked.
    Marking {
        doomed: u8,
    },
    /// Has looked at the holders: every snapshot before `oldest` may go.
    Looked {
        oldest: u8,
        doomed: u8,
    },
    Reused {
        doomed: u8,
    },
}

/// What a commit does to the retained root.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Retain {
    /// Nothing.
    Leave,
    /// Retains its own snapshot.
    Take,
    /// Releases the root retained.
    Release,
}

/// One thing that can happen. The number is which reader.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// The reader loads the committed sequence number.
    Load(usize),
    /// It stores it in its slot.
    Store(usize),
    /// It checks the committed sequence number again.
    Recheck(usize),
    /// It reads bytes of its snapshot.
    Read(usize),
    /// It checks its slot.
    Check(usize),
    /// It ends its snapshot.
    End(usize),
    /// The writer takes the lock.
    Begin,
    /// The writer decides the reader's lease has run out.
    Expire(usize),
    /// The writer looks at every holder.
    Look,
    /// The writer reuses what no holder it saw can read.
    Reuse,
    /// The writer commits.
    Commit(Retain),
    /// The checkpoint becomes the committed snapshot, durably.
    Checkpoint,
}

/// Everything that tells one moment from another.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct State {
    committed: u8,
    /// The newest durable checkpoint, as published.
    checkpoint: u8,
    retained: Option<u8>,
    /// Every snapshot before this has had pages reused.
    reused_before: u8,
    slots: [Slot; 2],
    readers: [Reader; 2],
    writer: Writer,
    expired: u8,
    /// A read returned bytes that were not its snapshot's.
    returned_reused: bool,
    /// A reader was told its snapshot had expired.
    refused_expired: bool,
}

impl Reclaiming {
    /// The oldest snapshot any holder the writer can see may still read.
    fn oldest_holder(&self, state: &State, doomed: u8) -> u8 {
        let protocol = &self.protocol;
        let mut oldest = state.committed;
        if protocol.checkpoint_holds {
            oldest = oldest.min(state.checkpoint);
        }
        if let (true, Some(root)) = (protocol.retained_root_holds, state.retained) {
            oldest = oldest.min(root);
        }
        for (reader, slot) in state.slots.iter().enumerate() {
            if let (true, Slot::Holding(snapshot)) = (protocol.readers_hold && doomed & (1 << reader) == 0, slot) {
                oldest = oldest.min(*snapshot);
            }
        }
        oldest
    }
}

impl Model for Reclaiming {
    type State = State;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        vec![State {
            committed: 0,
            checkpoint: 0,
            retained: None,
            reused_before: 0,
            slots: [Slot::Empty; 2],
            readers: [Reader::Idle; 2],
            writer: Writer::Idle,
            expired: 0,
            returned_reused: false,
            refused_expired: false,
        }]
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        for reader in 0..self.readers {
            match state.readers[reader] {
                Reader::Idle => actions.push(Action::Load(reader)),
                Reader::Loaded(_) => actions.push(Action::Store(reader)),
                Reader::Stored(_) => actions.push(Action::Recheck(reader)),
                Reader::Open(_) if self.protocol.slot_checked_after_reading => {
                    actions.extend([Action::Read(reader), Action::End(reader)]);
                }
                Reader::Open(_) => actions.extend([Action::Check(reader), Action::End(reader)]),
                Reader::HasRead { .. } => actions.push(Action::Check(reader)),
                Reader::Checked(_) => actions.push(Action::Read(reader)),
            }
        }
        match state.writer {
            Writer::Idle if state.committed < self.commits => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Marking { doomed } => {
                for reader in 0..self.readers {
                    let behind = matches!(state.slots[reader], Slot::Holding(snapshot) if snapshot < state.committed);
                    if behind && doomed & (1 << reader) == 0 && state.expired < self.expiries {
                        actions.push(Action::Expire(reader));
                    }
                }
                actions.push(Action::Look);
            }
            Writer::Looked { .. } => actions.push(Action::Reuse),
            Writer::Reused { .. } => {
                actions.push(Action::Commit(Retain::Leave));
                actions.push(Action::Commit(if state.retained.is_some() { Retain::Release } else { Retain::Take }));
            }
        }
        if state.checkpoint < state.committed {
            actions.push(Action::Checkpoint);
        }
        actions
    }

    fn apply(&self, state: &State, action: &Action) -> State {
        let mut state = state.clone();
        let wrong = |state: &State| -> ! { unreachable!("{action:?} in {state:?}") };
        match *action {
            Action::Load(reader) => state.readers[reader] = Reader::Loaded(state.committed),
            Action::Store(reader) => {
                let Reader::Loaded(snapshot) = state.readers[reader] else { wrong(&state) };
                state.slots[reader] = Slot::Holding(snapshot);
                state.readers[reader] = Reader::Stored(snapshot);
            }
            Action::Recheck(reader) => {
                let Reader::Stored(snapshot) = state.readers[reader] else { wrong(&state) };
                let moved = self.protocol.reader_rechecks && state.committed != snapshot;
                state.readers[reader] = if moved { Reader::Loaded(state.committed) } else { Reader::Open(snapshot) };
            }
            Action::Read(reader) => match state.readers[reader] {
                Reader::Open(snapshot) => {
                    state.readers[reader] = Reader::HasRead { snapshot, intact: snapshot >= state.reused_before };
                }
                // The slot was checked first, so nothing stands between these bytes and the caller.
                Reader::Checked(snapshot) => {
                    state.returned_reused |= snapshot < state.reused_before;
                    state.readers[reader] = Reader::Open(snapshot);
                }
                _ => wrong(&state),
            },
            Action::Check(reader) => {
                let expired = state.slots[reader] == Slot::Expired;
                state.refused_expired |= expired;
                state.readers[reader] = match state.readers[reader] {
                    _ if expired => {
                        state.slots[reader] = Slot::Empty;
                        Reader::Idle
                    }
                    Reader::HasRead { snapshot, intact } => {
                        state.returned_reused |= !intact;
                        Reader::Open(snapshot)
                    }
                    Reader::Open(snapshot) => Reader::Checked(snapshot),
                    _ => wrong(&state),
                };
            }
            Action::End(reader) => {
                state.slots[reader] = Slot::Empty;
                state.readers[reader] = Reader::Idle;
            }
            Action::Begin => state.writer = Writer::Marking { doomed: 0 },
            Action::Expire(reader) => {
                let Writer::Marking { doomed } = state.writer else { wrong(&state) };
                state.expired += 1;
                if self.protocol.expired_before_reuse {
                    state.slots[reader] = Slot::Expired;
                } else {
                    state.writer = Writer::Marking { doomed: doomed | 1 << reader };
                }
            }
            Action::Look => {
                let Writer::Marking { doomed } = state.writer else { wrong(&state) };
                state.writer = Writer::Looked { oldest: self.oldest_holder(&state, doomed), doomed };
            }
            Action::Reuse => {
                let Writer::Looked { oldest, doomed } = state.writer else { wrong(&state) };
                state.reused_before = state.reused_before.max(oldest);
                state.writer = Writer::Reused { doomed };
            }
            Action::Commit(retain) => {
                let Writer::Reused { doomed } = state.writer else { wrong(&state) };
                state.committed += 1;
                match retain {
                    Retain::Leave => {}
                    Retain::Take => state.retained = Some(state.committed),
                    Retain::Release => state.retained = None,
                }
                for reader in (0..self.readers).filter(|reader| doomed & (1 << reader) != 0) {
                    // Without the rule, the mark comes after the reuse it was meant to announce.
                    if matches!(state.slots[reader], Slot::Holding(_)) {
                        state.slots[reader] = Slot::Expired;
                    }
                }
                state.writer = Writer::Idle;
            }
            Action::Checkpoint => state.checkpoint = state.committed,
        }
        state
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Reader, Slot, State, Writer};

    /// No read returns bytes of a page reused since its snapshot.
    pub fn no_read_returns_reused_bytes(state: &State) -> bool {
        !state.returned_reused
    }

    /// A reader with a snapshot and a slot that is not expired can read all of it.
    pub fn a_reader_holds_its_snapshot(state: &State) -> bool {
        state.readers.iter().zip(&state.slots).all(|(reader, slot)| match (reader, slot) {
            (Reader::Open(snapshot) | Reader::Checked(snapshot), Slot::Holding(_)) => *snapshot >= state.reused_before,
            (Reader::HasRead { snapshot, .. }, Slot::Holding(_)) => *snapshot >= state.reused_before,
            _ => true,
        })
    }

    /// The newest durable checkpoint can be read, which is what recovery starts from.
    pub fn the_checkpoint_is_held(state: &State) -> bool {
        state.checkpoint >= state.reused_before
    }

    /// A retained root can be read.
    pub fn a_retained_root_is_held(state: &State) -> bool {
        state.retained.is_none_or(|root| root >= state.reused_before)
    }

    /// The committed snapshot can be read: nothing a reader about to start could want is gone.
    pub fn the_committed_snapshot_is_held(state: &State) -> bool {
        state.committed >= state.reused_before
    }

    /// The writer is between commits: the only states that need nothing more to happen.
    pub fn at_rest(state: &State) -> bool {
        state.writer == Writer::Idle
    }

    /// Pages are reused while a reader holds a snapshot older than the committed one.
    pub fn pages_are_reused_under_a_reader(state: &State) -> bool {
        state.reused_before > 0
            && state.readers.iter().zip(&state.slots).any(|(reader, slot)| {
                matches!((reader, slot), (Reader::Open(snapshot), Slot::Holding(_)) if *snapshot < state.committed)
            })
    }

    /// A reader held pages back: something committed since its snapshot could not be reused.
    pub fn a_reader_holds_pages_back(state: &State) -> bool {
        state.readers.iter().zip(&state.slots).any(|(reader, slot)| {
            let held =
                matches!((reader, slot), (Reader::Open(snapshot), Slot::Holding(_)) if *snapshot < state.checkpoint);
            held && state.reused_before < state.checkpoint && state.retained.is_none()
        })
    }

    /// A reader found the committed number moved under it and started over.
    pub fn a_reader_starts_over(state: &State) -> bool {
        state.readers.iter().zip(&state.slots).any(|(reader, slot)| {
            matches!((reader, slot), (Reader::Loaded(loaded), Slot::Holding(stored)) if loaded != stored)
        })
    }

    /// A reader read bytes of a page reused under it and was told its snapshot had expired.
    pub fn an_expired_reader_reads_reused_bytes(state: &State) -> bool {
        state
            .readers
            .iter()
            .zip(&state.slots)
            .any(|(reader, slot)| matches!((reader, slot), (Reader::HasRead { intact: false, .. }, Slot::Expired)))
    }

    /// A reader was told its snapshot had expired.
    pub fn a_reader_is_refused(state: &State) -> bool {
        state.refused_expired
    }

    /// A retained root is the oldest holder: it alone held pages back.
    pub fn a_retained_root_holds_pages_back(state: &State) -> bool {
        state.retained.is_some_and(|root| {
            root < state.checkpoint
                && state.reused_before == root
                && state.slots.iter().all(|slot| *slot == Slot::Empty)
        })
    }

    /// Everything before the committed snapshot has been reused.
    pub fn everything_older_is_reused(state: &State) -> bool {
        state.committed > 1 && state.reused_before == state.committed
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Protocol, Reclaiming, State};
    use crate::explore::{Check, Finding, Report};

    fn check(model: &Reclaiming) -> Check<'_, Reclaiming> {
        Check::new(model)
            .may_end(holds::at_rest)
            .always("no read returns reused bytes", holds::no_read_returns_reused_bytes)
            .always("a reader holds its snapshot", holds::a_reader_holds_its_snapshot)
            .always("the checkpoint is held", holds::the_checkpoint_is_held)
            .always("a retained root is held", holds::a_retained_root_is_held)
            .always("the committed snapshot is held", holds::the_committed_snapshot_is_held)
    }

    /// The one property a run without a rule is asked about, and whether it broke.
    fn breaks(model: &Reclaiming, property: &'static str, holds: fn(&State) -> bool) -> bool {
        let report: Report<Reclaiming> = Check::new(model).may_end(holds::at_rest).always(property, holds).run();
        match &report.finding {
            Finding::Broken { trace, .. } => {
                eprintln!("reclaim: broken: {property}, in {} steps", trace.steps.len());
                true
            }
            _ => panic!("{report}"),
        }
    }

    const RUN: Reclaiming = Reclaiming { protocol: Protocol::DESIGN, readers: 2, commits: 3, expiries: 2 };

    fn without(rule: fn(&mut Protocol)) -> Reclaiming {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Reclaiming { protocol, ..RUN }
    }

    /// The run, with what shows each holder and each race was reached.
    fn held(name: &str, model: &Reclaiming) {
        let report = check(model)
            .limit(6_000_000)
            .sometimes("pages are reused under a reader", holds::pages_are_reused_under_a_reader)
            .sometimes("a reader holds pages back", holds::a_reader_holds_pages_back)
            .sometimes("a reader starts over", holds::a_reader_starts_over)
            .sometimes("an expired reader reads reused bytes", holds::an_expired_reader_reads_reused_bytes)
            .sometimes("a reader is refused", holds::a_reader_is_refused)
            .sometimes("a retained root holds pages back", holds::a_retained_root_holds_pages_back)
            .sometimes("everything older is reused", holds::everything_older_is_reused)
            .run();
        report.assert_holds();
        eprintln!("reclaim: {name}: {} states, depth {}", report.states, report.depth);
    }

    // holds: reclaim.no-reuse-under-holder
    // holds: reader.expired-reads-nothing-reused
    #[test]
    fn no_page_is_reused_while_a_holder_can_read_it() {
        held("two readers", &Reclaiming { commits: 4, ..RUN });
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn no_page_is_reused_under_one_reader_over_more_commits() {
        held("one reader", &Reclaiming { readers: 1, commits: 5, expiries: 3, ..RUN });
    }

    #[test]
    fn a_reader_that_does_not_recheck_reads_reused_pages() {
        let model = without(|rules| rules.reader_rechecks = false);
        assert!(breaks(&model, "no read returns reused bytes", holds::no_read_returns_reused_bytes));
    }

    #[test]
    fn a_slot_checked_before_the_read_lets_reused_bytes_through() {
        let model = without(|rules| rules.slot_checked_after_reading = false);
        assert!(breaks(&model, "no read returns reused bytes", holds::no_read_returns_reused_bytes));
    }

    #[test]
    fn a_reader_marked_expired_after_the_reuse_returns_reused_bytes() {
        let model = without(|rules| rules.expired_before_reuse = false);
        assert!(breaks(&model, "no read returns reused bytes", holds::no_read_returns_reused_bytes));
    }

    #[test]
    fn without_the_checkpoint_as_a_holder_recovery_has_nothing_to_start_from() {
        let model = without(|rules| rules.checkpoint_holds = false);
        assert!(breaks(&model, "the checkpoint is held", holds::the_checkpoint_is_held));
    }

    #[test]
    fn a_retained_root_that_is_no_holder_is_reused_from_under_its_backup() {
        let model = without(|rules| rules.retained_root_holds = false);
        assert!(breaks(&model, "a retained root is held", holds::a_retained_root_is_held));
    }

    #[test]
    fn a_writer_that_ignores_the_slots_reuses_a_readers_pages() {
        let model = without(|rules| rules.readers_hold = false);
        assert!(breaks(&model, "no read returns reused bytes", holds::no_read_returns_reused_bytes));
    }
}
