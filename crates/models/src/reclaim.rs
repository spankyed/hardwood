//! When a page may be reused: the one rule of `docs/design.md`, Free space, with every holder it names.
//!
//! A commit frees the pages it replaced, and they wait in a queue keyed by that commit. The rule: an entry is
//! reusable once it is older than every holder, and the holders are the oldest unexpired reader, the oldest
//! checkpoint recovery may have to start from, and every retained root. The model keeps one number for all of it:
//! reusing the entries of commits up to `n` destroys every snapshot before `n`, and a holder of snapshot `s` can
//! still read while `s` is not before it.
//!
//! What it models step by step, because the order is the protocol:
//!
//! - **A reader starting**: mark its slot as pending, load the committed sequence number, swap the mark for the
//!   number. A writer that finds the mark gives the reader the newest commit as its snapshot, the reader's own
//!   swap is then refused, and it reads at what it was given. It never begins again. ([`Start`] has the other
//!   ways, each of which fails or loops.)
//! - **A writer**: mark the readers whose lease has run out, look at the holders once, a slot at a time, reuse,
//!   commit. A slot it gave a snapshot has a lease from when it was given, and is marked only if its reader has
//!   been stopped that long without seeing it ([`Action::Stall`]): time is not modelled, so a stall is.
//!
//! **Two kinds of run.** One counts: so many commits and expiries, every number as it is, and it is asked what
//! may never be, that a page is reused under a holder. The other does not ([`Reclaiming::for_ever`]): commits go
//! on, a number is kept as how far behind the newest commit it is and no further than a bound, and it is asked
//! what comes at some time, that a reader which starts has its snapshot. The second is asked nothing about
//! reuse, since two snapshots past the bound are one to it.
//! - **A read**: read the bytes, then check its own slot. A reader marked expired returns nothing.
//! - **Where a reader's tree is**: a commit's roots are more words than one, and a reader that read them while
//!   a writer published the next would have half of each. So the lock file publishes the catalog's root page and
//!   height in one word, which the writer stores before the committed number, and a reader loads that word once
//!   its slot holds a number. It reads the commit that word is of, which is never older than the one it holds,
//!   and holding the older keeps the newer whole: what a commit frees is reused only once no holder is older
//!   than that commit. The commit it read is the one its root page is stamped with.
//!
//! What it leaves out: which pages a commit frees (it frees, at worst, a page every older snapshot needs), the
//! free-extent tree, and how a lease is timed (any reader behind the newest commit may be expired at any time).
//!
//! Whether the bytes a reader has read were still its snapshot's is what the checks know and the reader does not:
//! it is kept with the checks, and the reader has only that it has read.

use crate::explore::{Parted, Whole};

/// The rule and the two protocols around it, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A reader checks the committed sequence number again after storing its slot, and starts over if it moved.
    pub reader_rechecks: bool,
    /// How a reader starts.
    pub start: Start,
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
    /// A slot a writer gave a snapshot has a lease of its own, counted from when it was given: it is marked
    /// expired only if its reader has stalled for that long without seeing it. A reader that reaches its swap
    /// within a lease of being given is started.
    pub given_has_a_lease: bool,
    /// The store by which a reader takes the snapshot it was given is a swap of the whole word, from given that
    /// snapshot to holding it, and is refused if the slot is anything else by then.
    pub given_is_taken_by_a_swap: bool,
    /// When a reader loads the published root.
    pub root: Root,
    /// The writer stores a commit's root before its number, and not after.
    pub root_before_committed: bool,
    /// A writer that finds a slot pending, and whose swap of it for given is then refused, counts what the slot holds
    /// by then. Without it, it counts nothing, as one that finds that the reader holds what it loaded, no older than
    /// the newest commit; and a reader may have loaded a number the commit before has passed since. The kernel counts
    /// nothing, and a slot then does not keep what it holds whole: its readers read the root word, and R12's reader
    /// loads the committed number again once its slot holds ([`Root::AsHeldWhereNewest`]). Counting the slot is the
    /// route R12 did not take.
    pub refused_give_counts_the_slot: bool,
}

/// When a reader loads the root it reads from, which is published in one word of its own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Root {
    /// It reads at the number its slot holds, as it could if every snapshot's roots were kept where it could find
    /// them. The rules of [`Start`] are what keep that sound.
    AsHeld,
    /// Once its slot holds a number, whichever way it came to.
    AfterHolding,
    /// With the committed number, as the one load: what it reads is then what was newest when it loaded, which a
    /// writer that gives it a snapshot puts behind what its slot holds.
    WithTheNumber,
    /// From a tree of the number its slot holds that it has from before, a snapshot ended (R12), where the committed
    /// number, loaded again once its slot holds, is still that number; and otherwise, once its slot holds a number,
    /// as [`Root::AfterHolding`]. Read at what it holds without the second load, it is [`Root::AsHeld`].
    AsHeldWhereNewest,
}

impl Protocol {
    /// Every rule.
    pub const DESIGN: Protocol = Protocol {
        reader_rechecks: true,
        start: Start::Pending(Found::Given),
        slot_checked_after_reading: true,
        expired_before_reuse: true,
        checkpoint_holds: true,
        retained_root_holds: true,
        readers_hold: true,
        given_has_a_lease: true,
        given_is_taken_by_a_swap: true,
        root: Root::AfterHolding,
        root_before_committed: true,
        refused_give_counts_the_slot: false,
    };
}

/// How a reader starts: how it comes to hold a snapshot that no writer reuses from under it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Start {
    /// It loads the committed number, stores it in its slot, and checks the number again, beginning again if it
    /// moved ([`Protocol::reader_rechecks`]). It is sound, and a commit inside each try keeps it beginning for
    /// ever.
    LoadStoreRecheck,
    /// It marks its slot as pending, loads the committed number, and swaps the mark for the number if the mark is
    /// still there. It never begins again. What a writer makes of a slot it finds pending is the rule.
    Pending(Found),
}

/// What a writer that looks at the holders makes of a slot it finds pending.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Found {
    /// Nothing: it is not a holder yet. That is also what counting it as a reader of the newest commit comes to.
    NotCounted,
    /// A reader of the snapshot that was newest when the write transaction before this one began.
    AtTheLookBefore,
    /// It gives the reader its snapshot: it swaps the mark for the newest commit, and the reader, finding its own
    /// swap refused, reads at what it was given.
    Given,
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
    /// If set, the run does not count: commits and expiries go on for ever, and a snapshot this many commits
    /// behind the newest or more is not told from one further behind ([`Parted::canonical`]). Such a run is
    /// asked what comes at some time, which a run that stops cannot be asked. It is asked nothing about what
    /// may be reused: two snapshots that far behind are one to it, and which of them is older is what that
    /// turns on.
    pub for_ever: Option<u8>,
}

/// A reader's slot in the lock file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    Empty,
    /// A reader is starting and has not said at which snapshot.
    Pending,
    /// The snapshot being read.
    Holding(u8),
    /// The snapshot a writer gave a reader that was starting, which the reader has not seen yet.
    Given(u8),
    /// Marked by the writer: its pages may be reused.
    Expired,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Reader {
    Idle,
    /// Has marked its slot as pending.
    Pended,
    /// Has loaded the committed number, with its slot still as it left it or as a writer has; and the root as it
    /// was then.
    Chose(u8, u8),
    /// Its swap was refused and it has seen the snapshot a writer gave it, which it has not yet taken; and the
    /// root it loaded with the committed number, if it loads them together ([`Root::WithTheNumber`]).
    Saw(u8, u8),
    /// Has loaded the committed sequence number.
    Loaded(u8),
    /// Has stored it in its slot.
    Stored(u8),
    /// Its slot holds this number, and it has not yet loaded the root it is to read from.
    Holds(u8),
    /// Its slot holds this number, it has a tree of it from before, and it is to load the committed number again
    /// ([`Root::AsHeldWhereNewest`]).
    Kept(u8),
    /// Has a snapshot, and no read under way: the commit whose root it loaded.
    Open(u8),
    /// Has read bytes of its snapshot, and has not yet checked its slot. Whether they were still that snapshot's
    /// it cannot know.
    HasRead(u8),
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
    /// Is looking at the holders, a slot at a time: the oldest it has found so far, and the slot it looks at next.
    Looking {
        oldest: u8,
        next: usize,
        doomed: u8,
    },
    /// Has found the slot it looks at pending, and is to swap it for given the newest commit.
    Giving {
        oldest: u8,
        next: usize,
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
    /// Has made the first of the commit's two stores, and not the second.
    Publishing,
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
    /// The reader marks its slot as pending.
    Pend(usize),
    /// The reader is stopped, while its slot holds a snapshot it was given and has not seen, for as long as a
    /// lease: a process paused, a thread parked. It is no step of the reader's, and what it does next is.
    Stall(usize),
    /// It swaps the mark for the number it loaded, or finds the mark gone and sees what is there.
    Swap(usize),
    /// It takes the snapshot it saw it was given: it swaps given for holding.
    Take(usize),
    /// It loads the published root, which is the tree it reads.
    Root(usize),
    /// It loads the committed number again, with a tree from before of the number its slot holds.
    Again(usize),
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
    /// The writer begins to look at the holders: the checkpoint and the retained root.
    Look,
    /// It looks at the next reader's slot: it loads it.
    See(usize),
    /// It swaps the slot it found pending for given the newest commit, and counts what the slot is if refused.
    Give(usize),
    /// The writer reuses what no holder it saw can read.
    Reuse,
    /// The writer commits: it makes the first of its two stores, the root or the number.
    Commit(Retain),
    /// It makes the second.
    Publish,
    /// The checkpoint becomes the committed snapshot, durably.
    Checkpoint,
}

/// What the system holds: the lock file, the pages, and where each reader and the writer is.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct System {
    committed: u8,
    /// The commit whose root is published.
    root: u8,
    /// The commit that was newest when the write transaction before the one now or last begun began.
    before: u8,
    /// And when that one began.
    begun: u8,
    /// The newest durable checkpoint, as published.
    checkpoint: u8,
    retained: Option<u8>,
    /// Every snapshot before this has had pages reused.
    reused_before: u8,
    slots: [Slot; 2],
    readers: [Reader; 2],
    /// The readers that have been stopped for a lease's time since their slot was given: a bit each.
    stalled: u8,
    writer: Writer,
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Ghost {
    /// The readers whose last read, not yet checked, was of bytes that were no longer their snapshot's: a bit
    /// each.
    read_reused: u8,
    /// A read returned bytes that were not its snapshot's.
    returned_reused: bool,
    /// A reader was told its snapshot had expired.
    refused_expired: bool,
}

/// How much of what [`Reclaiming`] allows has happened.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    expiries: u8,
}

/// Everything that tells one moment from another.
pub type State = Whole<System, Ghost, Spent>;

impl Reclaiming {
    /// What a reader is once its slot holds `held`: one with the root still to load, or, if it loaded it with the
    /// number, one reading from `root`.
    fn holds(&self, held: u8, root: u8) -> Reader {
        match self.protocol.root {
            Root::AsHeld => Reader::Open(held),
            Root::AfterHolding => Reader::Holds(held),
            Root::WithTheNumber => Reader::Open(root),
            Root::AsHeldWhereNewest => Reader::Kept(held),
        }
    }

    /// Where a writer goes once it has looked at slot `next`.
    fn after(&self, oldest: u8, next: usize, doomed: u8) -> Writer {
        if next + 1 == self.readers {
            Writer::Looked { oldest, doomed }
        } else {
            Writer::Looking { oldest, next: next + 1, doomed }
        }
    }

    /// The oldest snapshot the holders that are not readers may still read: what a look begins from.
    fn oldest_but_for_readers(&self, system: &System) -> u8 {
        let protocol = &self.protocol;
        let mut oldest = system.committed;
        if protocol.checkpoint_holds {
            oldest = oldest.min(system.checkpoint);
        }
        if let (true, Some(root)) = (protocol.retained_root_holds, system.retained) {
            oldest = oldest.min(root);
        }
        oldest
    }

    /// The writer looks at one reader's slot: what the slot is left as, and the oldest snapshot it then knows of.
    fn sees(&self, system: &System, reader: usize, oldest: u8, doomed: u8) -> (Slot, u8) {
        let slot = system.slots[reader];
        let counted = self.protocol.readers_hold && doomed & (1 << reader) == 0;
        match (slot, self.protocol.start) {
            (Slot::Holding(snapshot) | Slot::Given(snapshot), _) if counted => (slot, oldest.min(snapshot)),
            // Loaded pending, it is given in a step of its own ([`Action::Give`]).
            (Slot::Pending, Start::Pending(Found::Given)) => (slot, oldest),
            (Slot::Pending, Start::Pending(Found::AtTheLookBefore)) if counted => (slot, oldest.min(system.before)),
            _ => (slot, oldest),
        }
    }
}

impl Parted for Reclaiming {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let system = System {
            committed: 0,
            root: 0,
            checkpoint: 0,
            retained: None,
            reused_before: 0,
            slots: [Slot::Empty; 2],
            readers: [Reader::Idle; 2],
            stalled: 0,
            writer: Writer::Idle,
            before: 0,
            begun: 0,
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for reader in 0..self.readers {
            match system.readers[reader] {
                Reader::Idle if self.protocol.start == Start::LoadStoreRecheck => actions.push(Action::Load(reader)),
                Reader::Idle => actions.push(Action::Pend(reader)),
                Reader::Pended => actions.push(Action::Load(reader)),
                Reader::Chose(..) => actions.push(Action::Swap(reader)),
                Reader::Saw(..) => actions.push(Action::Take(reader)),
                Reader::Holds(_) => actions.push(Action::Root(reader)),
                Reader::Kept(_) => actions.push(Action::Again(reader)),
                Reader::Loaded(_) => actions.push(Action::Store(reader)),
                Reader::Stored(_) => actions.push(Action::Recheck(reader)),
                Reader::Open(_) if self.protocol.slot_checked_after_reading => {
                    actions.extend([Action::Read(reader), Action::End(reader)]);
                }
                Reader::Open(_) => actions.extend([Action::Check(reader), Action::End(reader)]),
                Reader::HasRead(_) => actions.push(Action::Check(reader)),
                Reader::Checked(_) => actions.push(Action::Read(reader)),
            }
            let given = matches!(system.slots[reader], Slot::Given(_));
            if given && self.protocol.given_has_a_lease && system.stalled & (1 << reader) == 0 {
                actions.push(Action::Stall(reader));
            }
        }
        match system.writer {
            Writer::Idle if spent.commits < self.commits || self.for_ever.is_some() => actions.push(Action::Begin),
            Writer::Idle => {}
            Writer::Marking { doomed } => {
                for reader in 0..self.readers {
                    let behind = match system.slots[reader] {
                        Slot::Holding(snapshot) => snapshot < system.committed,
                        // A given slot's lease has run out only if its reader has been stopped that long.
                        Slot::Given(snapshot) => {
                            let lease_ran_out = system.stalled & (1 << reader) != 0 || !self.protocol.given_has_a_lease;
                            snapshot < system.committed && lease_ran_out
                        }
                        Slot::Empty | Slot::Pending | Slot::Expired => false,
                    };
                    let may = spent.expiries < self.expiries || self.for_ever.is_some();
                    if behind && doomed & (1 << reader) == 0 && may {
                        actions.push(Action::Expire(reader));
                    }
                }
                actions.push(Action::Look);
            }
            Writer::Looking { next, .. } => actions.push(Action::See(next)),
            Writer::Giving { next, .. } => actions.push(Action::Give(next)),
            Writer::Looked { .. } => actions.push(Action::Reuse),
            Writer::Reused { .. } => {
                actions.push(Action::Commit(Retain::Leave));
                actions.push(Action::Commit(if system.retained.is_some() { Retain::Release } else { Retain::Take }));
            }
            Writer::Publishing => actions.push(Action::Publish),
        }
        if system.checkpoint < system.committed {
            actions.push(Action::Checkpoint);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        let wrong = |system: &System| -> ! { unreachable!("{action:?} in {system:?}") };
        // A reader that takes a step is not stopped.
        if let Some(reader) = action.reader() {
            system.stalled &= !(1 << reader);
        }
        match *action {
            Action::Load(reader) => {
                system.readers[reader] = match system.readers[reader] {
                    // The root as it is now, which a reader that loads it with the number reads from.
                    Reader::Pended => Reader::Chose(system.committed, system.root),
                    _ => Reader::Loaded(system.committed),
                };
            }
            Action::Pend(reader) => {
                system.slots[reader] = Slot::Pending;
                system.readers[reader] = Reader::Pended;
            }
            Action::Stall(reader) => system.stalled |= 1 << reader,
            Action::Swap(reader) => {
                let Reader::Chose(chosen, root) = system.readers[reader] else { wrong(&system) };
                system.readers[reader] = match system.slots[reader] {
                    Slot::Pending => {
                        system.slots[reader] = Slot::Holding(chosen);
                        self.holds(chosen, root)
                    }
                    // A writer got there first and said which. The reader has seen it, and has still to take it:
                    // the slot is the writer's word until the reader's own is in it.
                    Slot::Given(given) => Reader::Saw(given, root),
                    Slot::Holding(held) => self.holds(held, root),
                    Slot::Expired | Slot::Empty => {
                        system.slots[reader] = Slot::Empty;
                        Reader::Idle
                    }
                };
            }
            Action::Take(reader) => {
                let Reader::Saw(given, root) = system.readers[reader] else { wrong(&system) };
                // The swap is of the whole word: from given this snapshot, and from nothing else. A writer may
                // have marked the slot expired since the reader saw it, and a store that did not look would put
                // the reader's word over the mark and have it read at a snapshot whose pages may be gone. Nothing
                // sets a slot back to given the same snapshot between the seeing and the taking: only the
                // reader's own mark makes a slot pending again. The day a writer may give again without one,
                // comparing the kind and not the number is the bug.
                let still_given = system.slots[reader] == Slot::Given(given);
                system.readers[reader] = if still_given || !self.protocol.given_is_taken_by_a_swap {
                    system.slots[reader] = Slot::Holding(given);
                    self.holds(given, root)
                } else {
                    system.slots[reader] = Slot::Empty;
                    Reader::Idle
                };
            }
            Action::Store(reader) => {
                let Reader::Loaded(snapshot) = system.readers[reader] else { wrong(&system) };
                system.slots[reader] = Slot::Holding(snapshot);
                system.readers[reader] = Reader::Stored(snapshot);
            }
            Action::Recheck(reader) => {
                let Reader::Stored(snapshot) = system.readers[reader] else { wrong(&system) };
                let moved = self.protocol.reader_rechecks && system.committed != snapshot;
                system.readers[reader] =
                    if moved { Reader::Loaded(system.committed) } else { self.holds(snapshot, snapshot) };
            }
            Action::Root(reader) => {
                let Reader::Holds(_) = system.readers[reader] else { wrong(&system) };
                system.readers[reader] = Reader::Open(system.root);
            }
            Action::Again(reader) => {
                let Reader::Kept(held) = system.readers[reader] else { wrong(&system) };
                system.readers[reader] =
                    if system.committed == held { Reader::Open(held) } else { Reader::Holds(held) };
            }
            Action::Read(reader) => {
                system.readers[reader] = match system.readers[reader] {
                    Reader::Open(snapshot) => Reader::HasRead(snapshot),
                    // The slot was checked first, so nothing stands between these bytes and the caller.
                    Reader::Checked(snapshot) => Reader::Open(snapshot),
                    _ => wrong(&system),
                };
            }
            Action::Check(reader) => {
                system.readers[reader] = match system.readers[reader] {
                    _ if system.slots[reader] == Slot::Expired => {
                        system.slots[reader] = Slot::Empty;
                        Reader::Idle
                    }
                    Reader::HasRead(snapshot) => Reader::Open(snapshot),
                    Reader::Open(snapshot) => Reader::Checked(snapshot),
                    _ => wrong(&system),
                };
            }
            Action::End(reader) => {
                system.slots[reader] = Slot::Empty;
                system.readers[reader] = Reader::Idle;
            }
            Action::Begin => {
                (system.before, system.begun) = (system.begun, system.committed);
                system.writer = Writer::Marking { doomed: 0 };
            }
            Action::Expire(reader) => {
                let Writer::Marking { doomed } = system.writer else { wrong(&system) };
                if self.protocol.expired_before_reuse {
                    system.slots[reader] = Slot::Expired;
                } else {
                    system.writer = Writer::Marking { doomed: doomed | 1 << reader };
                }
            }
            Action::Look => {
                let Writer::Marking { doomed } = system.writer else { wrong(&system) };
                let oldest = self.oldest_but_for_readers(&system);
                system.writer = match self.readers {
                    0 => Writer::Looked { oldest, doomed },
                    _ => Writer::Looking { oldest, next: 0, doomed },
                };
            }
            Action::See(reader) => {
                let Writer::Looking { oldest, next, doomed } = system.writer else { wrong(&system) };
                let pending = system.slots[reader] == Slot::Pending;
                let (slot, oldest) = self.sees(&system, reader, oldest, doomed);
                system.slots[reader] = slot;
                system.writer = if pending && self.protocol.start == Start::Pending(Found::Given) {
                    Writer::Giving { oldest, next, doomed }
                } else {
                    self.after(oldest, next, doomed)
                };
            }
            Action::Give(reader) => {
                let Writer::Giving { oldest, next, doomed } = system.writer else { wrong(&system) };
                let counted = self.protocol.readers_hold && doomed & (1 << reader) == 0;
                let oldest = match system.slots[reader] {
                    Slot::Pending => {
                        system.slots[reader] = Slot::Given(system.committed);
                        oldest
                    }
                    // Refused: the reader's own swap went first.
                    Slot::Holding(held) if counted && self.protocol.refused_give_counts_the_slot => oldest.min(held),
                    _ => oldest,
                };
                system.writer = self.after(oldest, next, doomed);
            }
            Action::Reuse => {
                let Writer::Looked { oldest, doomed } = system.writer else { wrong(&system) };
                system.reused_before = system.reused_before.max(oldest);
                system.writer = Writer::Reused { doomed };
            }
            Action::Commit(retain) => {
                let Writer::Reused { doomed } = system.writer else { wrong(&system) };
                // The first of the two stores, and the number the commit is.
                if self.protocol.root_before_committed {
                    system.root = system.committed + 1;
                } else {
                    system.committed += 1;
                }
                let new = system.committed.max(system.root);
                match retain {
                    Retain::Leave => {}
                    Retain::Take => system.retained = Some(new),
                    Retain::Release => system.retained = None,
                }
                for reader in (0..self.readers).filter(|reader| doomed & (1 << reader) != 0) {
                    // Without the rule, the mark comes after the reuse it was meant to announce.
                    if matches!(system.slots[reader], Slot::Holding(_) | Slot::Given(_)) {
                        system.slots[reader] = Slot::Expired;
                    }
                }
                system.writer = Writer::Publishing;
            }
            Action::Publish => {
                let Writer::Publishing = system.writer else { wrong(&system) };
                let new = system.committed.max(system.root);
                (system.committed, system.root) = (new, new);
                system.writer = Writer::Idle;
            }
            Action::Checkpoint => system.checkpoint = system.committed,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, _: &System) -> Ghost {
        let mut ghost = *ghost;
        match *action {
            Action::Read(reader) => match before.readers[reader] {
                Reader::Open(snapshot) => {
                    ghost.read_reused |= u8::from(snapshot < before.reused_before) << reader;
                }
                Reader::Checked(snapshot) => ghost.returned_reused |= snapshot < before.reused_before,
                _ => unreachable!("{action:?} in {before:?}"),
            },
            Action::Check(reader) => {
                let expired = before.slots[reader] == Slot::Expired;
                ghost.refused_expired |= expired;
                // What it read and was not refused, its caller has.
                let returned = !expired && matches!(before.readers[reader], Reader::HasRead(_));
                ghost.returned_reused |= returned && ghost.read_reused & (1 << reader) != 0;
                ghost.read_reused &= !(1 << reader);
            }
            Action::Load(_)
            | Action::Pend(_)
            | Action::Stall(_)
            | Action::Swap(_)
            | Action::Take(_)
            | Action::Root(_)
            | Action::Again(_)
            | Action::Give(_)
            | Action::Publish
            | Action::See(_)
            | Action::Store(_)
            | Action::Recheck(_)
            | Action::End(_)
            | Action::Begin
            | Action::Expire(_)
            | Action::Look
            | Action::Reuse
            | Action::Commit(_)
            | Action::Checkpoint => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        if self.for_ever.is_some() {
            return spent;
        }
        match action {
            Action::Commit(_) => spent.commits += 1,
            Action::Expire(_) => spent.expiries += 1,
            _ => {}
        }
        spent
    }

    /// A run that does not count has every number as how far behind the newest commit it is, and no further
    /// than `far`: the newest commit is always `far`, and what is `far` behind or more is 0.
    ///
    /// This hides no run in which a reader is never started. A start is refused in one way: the swap finds the
    /// slot expired or empty. A slot gets there only by [`Action::Expire`], whose one comparison of numbers is
    /// whether the slot's snapshot is behind the newest commit, and any `far` of 1 or more keeps that apart from
    /// being equal to it. What the cut does merge, which of two snapshots both `far` behind is the older, feeds
    /// the oldest holder, what has been reused and what the checks keep, and none of those makes a step of a
    /// reader or of the writer possible or not. So no two states with different steps are merged, and a round
    /// here is a run of the model that counts. The bounds the test runs are witnesses to that, not the argument.
    fn canonical(&self, mut state: State) -> State {
        let Some(far) = self.for_ever else { return state };
        let system = &mut state.system;
        // Between a commit's two stores one of the two numbers is a commit ahead of the other.
        let newest = system.committed.max(system.root);
        let near = |number: &mut u8| *number = far - (newest - *number).min(far);
        let numbers = [&mut system.committed, &mut system.root, &mut system.before, &mut system.begun];
        let numbers = numbers.into_iter().chain([&mut system.checkpoint]);
        numbers.chain([&mut system.reused_before]).chain(&mut system.retained).for_each(near);
        for slot in &mut system.slots {
            if let Slot::Holding(snapshot) | Slot::Given(snapshot) = slot {
                near(snapshot);
            }
        }
        for reader in &mut system.readers {
            match reader {
                Reader::Chose(snapshot, root) | Reader::Saw(snapshot, root) => {
                    near(snapshot);
                    near(root);
                }
                Reader::Holds(snapshot)
                | Reader::Kept(snapshot)
                | Reader::Loaded(snapshot)
                | Reader::Stored(snapshot)
                | Reader::Open(snapshot)
                | Reader::HasRead(snapshot)
                | Reader::Checked(snapshot) => near(snapshot),
                Reader::Idle | Reader::Pended => {}
            }
        }
        if let Writer::Looking { oldest, .. } | Writer::Giving { oldest, .. } | Writer::Looked { oldest, .. } =
            &mut system.writer
        {
            near(oldest);
        }
        state
    }
}

impl Action {
    /// The reader whose step it is, if it is a reader's.
    #[must_use]
    pub fn reader(&self) -> Option<usize> {
        match *self {
            Action::Load(reader)
            | Action::Pend(reader)
            | Action::Swap(reader)
            | Action::Take(reader)
            | Action::Root(reader)
            | Action::Again(reader)
            | Action::Store(reader)
            | Action::Recheck(reader)
            | Action::Read(reader)
            | Action::Check(reader)
            | Action::End(reader) => Some(reader),
            // Being stopped is not a step.
            Action::Stall(_)
            | Action::Begin
            | Action::Expire(_)
            | Action::Look
            | Action::See(_)
            | Action::Give(_)
            | Action::Reuse
            | Action::Commit(_)
            | Action::Publish
            | Action::Checkpoint => None,
        }
    }

    /// Whether it is the writer's step.
    #[must_use]
    pub fn is_the_writers(&self) -> bool {
        matches!(
            self,
            Action::Begin
                | Action::Expire(_)
                | Action::Look
                | Action::See(_)
                | Action::Give(_)
                | Action::Reuse
                | Action::Commit(_)
                | Action::Publish
        )
    }
}

/// What must hold, and what must be reached for the rest to mean anything.
pub mod holds {
    use super::{Reader, Slot, State, Writer};

    /// The first reader has begun to start and has no snapshot yet.
    pub fn the_first_reader_is_starting(state: &State) -> bool {
        matches!(
            state.system.readers[0],
            Reader::Pended | Reader::Chose(..) | Reader::Saw(..) | Reader::Loaded(_) | Reader::Stored(_)
        )
    }

    /// The first reader has a snapshot.
    pub fn the_first_reader_has_started(state: &State) -> bool {
        matches!(
            state.system.readers[0],
            Reader::Holds(_) | Reader::Kept(_) | Reader::Open(_) | Reader::HasRead(_) | Reader::Checked(_)
        )
    }

    /// The first reader has been stopped for a lease's time with a snapshot it was given and has not seen.
    pub fn the_first_reader_has_stalled(state: &State) -> bool {
        state.system.stalled & 1 != 0
    }

    /// A reader saw the snapshot it was given, and the writer marked the slot expired before the reader took it.
    pub fn a_given_slot_is_expired_between_the_seeing_and_the_taking(state: &State) -> bool {
        let seen = |reader: &Reader| matches!(reader, Reader::Saw(..));
        state
            .system
            .readers
            .iter()
            .zip(&state.system.slots)
            .any(|(reader, slot)| seen(reader) && *slot == Slot::Expired)
    }

    /// A slot was marked expired while its reader was still starting: the reader will find it so and begin again.
    pub fn a_starting_reader_is_expired(state: &State) -> bool {
        let starting = |reader: &Reader| matches!(reader, Reader::Pended | Reader::Chose(..) | Reader::Saw(..));
        state
            .system
            .readers
            .iter()
            .zip(&state.system.slots)
            .any(|(reader, slot)| starting(reader) && *slot == Slot::Expired)
    }

    /// No read returns bytes of a page reused since its snapshot.
    pub fn no_read_returns_reused_bytes(state: &State) -> bool {
        !state.ghost.returned_reused
    }

    /// A reader with a snapshot and a slot that is not expired can read all of it.
    pub fn a_reader_holds_its_snapshot(state: &State) -> bool {
        state.system.readers.iter().zip(&state.system.slots).all(|(reader, slot)| match (reader, slot) {
            (Reader::Open(snapshot) | Reader::Checked(snapshot) | Reader::HasRead(snapshot), Slot::Holding(_)) => {
                *snapshot >= state.system.reused_before
            }
            _ => true,
        })
    }

    /// A reader that has its tree and a slot that is not expired reads a commit nothing has been reused from.
    /// Unlike [`a_reader_holds_its_snapshot`], it says nothing of the number the slot holds.
    pub fn a_reader_reads_what_is_whole(state: &State) -> bool {
        state.system.readers.iter().zip(&state.system.slots).all(|(reader, slot)| match (reader, slot) {
            (Reader::Open(read) | Reader::Checked(read) | Reader::HasRead(read), Slot::Holding(_)) => {
                *read >= state.system.reused_before
            }
            _ => true,
        })
    }

    /// A slot that holds a number, its reader past its start, keeps that commit whole: what R12's reader, which reads
    /// a tree of the number its slot holds, kept from before, needs (`docs/track.md`).
    pub fn a_slot_keeps_what_it_holds_whole(state: &State) -> bool {
        state.system.readers.iter().zip(&state.system.slots).all(|(reader, slot)| match (reader, slot) {
            (
                Reader::Holds(_) | Reader::Kept(_) | Reader::Open(_) | Reader::HasRead(_) | Reader::Checked(_),
                Slot::Holding(held),
            ) => *held >= state.system.reused_before,
            _ => true,
        })
    }

    /// A reader with a tree from before holds a number the committed number has passed: loading it again, it reads
    /// the published root instead.
    pub fn a_reader_with_a_tree_kept_finds_the_number_passed(state: &State) -> bool {
        state.system.readers.iter().any(|reader| matches!(reader, Reader::Kept(held) if *held < state.system.committed))
    }

    /// A writer's swap of a slot it found pending was refused: the reader's own went first.
    pub fn a_writers_give_is_refused(state: &State) -> bool {
        let system = &state.system;
        let Writer::Giving { next, .. } = system.writer else { return false };
        matches!(system.slots[next], Slot::Holding(held) if held < system.committed)
    }

    /// The newest durable checkpoint can be read, which is what recovery starts from.
    pub fn the_checkpoint_is_held(state: &State) -> bool {
        state.system.checkpoint >= state.system.reused_before
    }

    /// A retained root can be read.
    pub fn a_retained_root_is_held(state: &State) -> bool {
        state.system.retained.is_none_or(|root| root >= state.system.reused_before)
    }

    /// The committed snapshot can be read: nothing a reader about to start could want is gone.
    pub fn the_committed_snapshot_is_held(state: &State) -> bool {
        state.system.committed >= state.system.reused_before
    }

    /// The writer is between commits: the only states that need nothing more to happen.
    pub fn at_rest(state: &State) -> bool {
        state.system.writer == Writer::Idle
    }

    /// Pages are reused while a reader holds a snapshot older than the committed one.
    pub fn pages_are_reused_under_a_reader(state: &State) -> bool {
        state.system.reused_before > 0
            && state.system.readers.iter().zip(&state.system.slots).any(|(reader, slot)| {
                matches!((reader, slot), (Reader::Open(snapshot), Slot::Holding(_)) if *snapshot < state.system.committed)
            })
    }

    /// A reader held pages back: something committed since its snapshot could not be reused.
    pub fn a_reader_holds_pages_back(state: &State) -> bool {
        state.system.readers.iter().zip(&state.system.slots).any(|(reader, slot)| {
            let held =
                matches!((reader, slot), (Reader::Open(snapshot), Slot::Holding(_)) if *snapshot < state.system.checkpoint);
            held && state.system.reused_before < state.system.checkpoint && state.system.retained.is_none()
        })
    }

    /// A reader found the committed number moved under it and started over.
    pub fn a_reader_starts_over(state: &State) -> bool {
        state.system.readers.iter().zip(&state.system.slots).any(|(reader, slot)| {
            matches!((reader, slot), (Reader::Loaded(loaded), Slot::Holding(stored)) if loaded != stored)
        })
    }

    /// A reader read bytes of a page reused under it and was told its snapshot had expired.
    pub fn an_expired_reader_reads_reused_bytes(state: &State) -> bool {
        (0..state.system.readers.len()).any(|reader| {
            matches!(state.system.readers[reader], Reader::HasRead(_))
                && state.system.slots[reader] == Slot::Expired
                && state.ghost.read_reused & (1 << reader) != 0
        })
    }

    /// A reader was told its snapshot had expired.
    pub fn a_reader_is_refused(state: &State) -> bool {
        state.ghost.refused_expired
    }

    /// A retained root is the oldest holder: it alone held pages back.
    pub fn a_retained_root_holds_pages_back(state: &State) -> bool {
        state.system.retained.is_some_and(|root| {
            root < state.system.checkpoint
                && state.system.reused_before == root
                && state.system.slots.iter().all(|slot| *slot == Slot::Empty)
        })
    }

    /// A writer has given a starting reader its snapshot, and the reader has not yet found that out.
    pub fn a_writer_gives_a_reader_its_snapshot(state: &State) -> bool {
        state
            .system
            .readers
            .iter()
            .zip(&state.system.slots)
            .any(|(reader, slot)| matches!((reader, slot), (Reader::Chose(..) | Reader::Pended, Slot::Given(_))))
    }

    /// A reader has loaded the number it means to read at while the writer is part-way through its look.
    pub fn a_reader_chooses_while_a_writer_looks(state: &State) -> bool {
        matches!(state.system.writer, Writer::Looking { .. })
            && state.system.readers.iter().any(|reader| matches!(reader, Reader::Chose(..)))
    }

    /// A reader reads a commit newer than the number its slot holds: the root it loaded is of a commit made
    /// since.
    pub fn a_reader_reads_a_commit_newer_than_it_holds(state: &State) -> bool {
        state
            .system
            .readers
            .iter()
            .zip(&state.system.slots)
            .any(|(reader, slot)| matches!((reader, slot), (Reader::Open(read), Slot::Holding(held)) if read > held))
    }

    /// Everything before the committed snapshot has been reused.
    pub fn everything_older_is_reused(state: &State) -> bool {
        state.system.committed > 1 && state.system.reused_before == state.system.committed
    }
}

#[cfg(test)]
mod tests {
    use super::holds;
    use super::{Found, Protocol, Reclaiming, Start, State};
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

    /// As [`check`], and a slot keeps what it holds whole: what a writer whose refused give counts the slot keeps, the
    /// route R12 did not take, and a reader that reads at what its slot holds with no second load needs. The design
    /// does not keep it, and its readers do not need it.
    fn check_slots(model: &Reclaiming) -> Check<'_, Reclaiming> {
        check(model).always("a slot keeps what it holds whole", holds::a_slot_keeps_what_it_holds_whole)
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

    const RUN: Reclaiming =
        Reclaiming { protocol: Protocol::DESIGN, readers: 2, commits: 3, expiries: 2, for_ever: None };

    fn without(rule: fn(&mut Protocol)) -> Reclaiming {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Reclaiming { protocol, ..RUN }
    }

    /// The run, with what shows each holder and each race was reached.
    fn held(name: &str, model: &Reclaiming) {
        let report = check(model)
            .limit(30_000_000)
            .sometimes("pages are reused under a reader", holds::pages_are_reused_under_a_reader)
            .sometimes("a reader holds pages back", holds::a_reader_holds_pages_back)
            .sometimes("a writer gives a reader its snapshot", holds::a_writer_gives_a_reader_its_snapshot)
            .sometimes("a starting reader is expired", holds::a_starting_reader_is_expired)
            .sometimes(
                "a given slot is expired between the seeing and the taking",
                holds::a_given_slot_is_expired_between_the_seeing_and_the_taking,
            )
            .sometimes("a reader chooses while a writer looks", holds::a_reader_chooses_while_a_writer_looks)
            .sometimes("an expired reader reads reused bytes", holds::an_expired_reader_reads_reused_bytes)
            .sometimes("a reader is refused", holds::a_reader_is_refused)
            .sometimes("a retained root holds pages back", holds::a_retained_root_holds_pages_back)
            .sometimes("everything older is reused", holds::everything_older_is_reused)
            .sometimes(
                "a reader reads a commit newer than it holds",
                holds::a_reader_reads_a_commit_newer_than_it_holds,
            )
            .sometimes("a writer's give is refused", holds::a_writers_give_is_refused)
            .run();
        report.assert_holds();
        eprintln!("reclaim: {name}: {} states, depth {}", report.states, report.depth);
    }

    /// The route R12 did not take: a writer whose give is refused counts what the slot then holds.
    fn counting_the_slot(model: Reclaiming) -> Reclaiming {
        Reclaiming { protocol: Protocol { refused_give_counts_the_slot: true, ..model.protocol }, ..model }
    }

    fn reading(root: super::Root, model: Reclaiming) -> Reclaiming {
        Reclaiming { protocol: Protocol { root, ..model.protocol }, ..model }
    }

    /// Counting nothing for a slot whose give was refused, as the kernel does, a writer reuses what the commit after the
    /// number the reader loaded freed: that commit's pages, while the slot holds it. A reader of the published root
    /// reads the newer commit and is not harmed; but the slot does not keep what it holds.
    #[test]
    fn a_refused_give_that_counts_nothing_leaves_a_slot_that_does_not_keep_what_it_holds() {
        let model = RUN;
        assert!(breaks(&model, "a slot keeps what it holds whole", holds::a_slot_keeps_what_it_holds_whole));
        let report = check(&model)
            .limit(30_000_000)
            .sometimes("a writer's give is refused", holds::a_writers_give_is_refused)
            .run();
        report.assert_holds();
        eprintln!("reclaim: a refused give counting nothing, read at the root: {} states", report.states);
    }

    /// And a reader that reads a tree of what its slot holds, kept from before, reads pages reused under it there:
    /// R12 without its second load of the committed number.
    #[test]
    fn a_reader_of_a_tree_it_kept_reads_reused_pages_where_a_refused_give_counts_nothing() {
        let model = reading(super::Root::AsHeld, RUN);
        assert!(breaks(&model, "a reader holds its snapshot", holds::a_reader_holds_its_snapshot));
    }

    /// With the second load, R12's (d), what it reads is whole, the refused give counting nothing.
    #[test]
    fn a_reader_of_a_tree_it_kept_that_finds_the_committed_number_still_its_own_reads_nothing_reused() {
        let model = reading(super::Root::AsHeldWhereNewest, RUN);
        let report = check(&model)
            .limit(30_000_000)
            .sometimes("a writer's give is refused", holds::a_writers_give_is_refused)
            .sometimes(
                "a reader with a tree kept finds the number passed",
                holds::a_reader_with_a_tree_kept_finds_the_number_passed,
            )
            .run();
        report.assert_holds();
        eprintln!("reclaim: a kept tree read where the number is still its own: {} states", report.states);
    }

    /// With the refused give counting the slot, a reader may read a tree it kept at what its slot holds, with no
    /// second load.
    #[test]
    fn where_a_refused_give_counts_the_slot_a_reader_reads_a_tree_it_kept_at_what_it_holds() {
        kept("a kept tree, read at what the slot holds", &reading(super::Root::AsHeld, counting_the_slot(RUN)));
    }

    /// And with both.
    #[test]
    fn where_a_refused_give_counts_the_slot_a_reader_with_a_tree_kept_may_load_the_number_again() {
        kept("a kept tree, the number loaded again", &reading(super::Root::AsHeldWhereNewest, counting_the_slot(RUN)));
    }

    /// A run of a reader that reads a tree it kept: every property, and the race reached.
    fn kept(name: &str, model: &Reclaiming) {
        let report = check_slots(model)
            .limit(30_000_000)
            .sometimes("pages are reused under a reader", holds::pages_are_reused_under_a_reader)
            .sometimes("a writer's give is refused", holds::a_writers_give_is_refused)
            .sometimes("a reader is refused", holds::a_reader_is_refused)
            .run();
        report.assert_holds();
        eprintln!("reclaim: {name}: {} states, depth {}", report.states, report.depth);
    }

    // holds: reclaim.no-reuse-under-holder
    // holds: reader.expired-reads-nothing-reused
    #[test]
    fn no_page_is_reused_while_a_holder_can_read_it() {
        held("two readers", &RUN);
    }

    /// The same over a fourth commit, which the root's two stores and a reader's load of it make 18.6 million
    /// states.
    // holds: reclaim.no-reuse-under-holder
    // holds: reader.expired-reads-nothing-reused
    #[test]
    #[ignore = "18.6 million states, 2.9 GB: the nightly's long job runs it"]
    fn no_page_is_reused_while_a_holder_can_read_it_over_four_commits() {
        held("two readers, four commits", &Reclaiming { commits: 4, ..RUN });
    }

    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn no_page_is_reused_under_one_reader_over_more_commits() {
        held("one reader", &Reclaiming { readers: 1, commits: 5, expiries: 3, ..RUN });
    }

    fn starting(start: Start, model: Reclaiming) -> Reclaiming {
        Reclaiming { protocol: Protocol { start, ..model.protocol }, ..model }
    }

    /// The model as it was before the root had a word of its own: a reader reads at the number its slot holds.
    /// The rules of the start are what keep that sound, and the runs without each are of it.
    fn as_held(model: Reclaiming) -> Reclaiming {
        Reclaiming { protocol: Protocol { root: super::Root::AsHeld, ..model.protocol }, ..model }
    }

    /// A mark that counts for nothing is a reader no writer sees: it chooses a snapshot, a writer reuses its
    /// pages, and its swap goes through.
    #[test]
    fn a_mark_that_is_not_counted_lets_a_writer_reuse_what_the_reader_then_takes() {
        let model = as_held(starting(Start::Pending(Found::NotCounted), RUN));
        assert!(breaks(&model, "a reader holds its snapshot", holds::a_reader_holds_its_snapshot));
    }

    /// Counted as a reader of the commit that was newest when the write transaction before began, the mark holds
    /// what a reader chooses just after it. It does not hold what a reader chose two transactions ago and has
    /// not yet swapped in: a reader that stalls is seen by look after look, and the number it is counted at
    /// rises with every transaction, past what it chose.
    #[test]
    fn a_mark_counted_at_the_look_before_rises_past_what_a_stalled_reader_chose() {
        let model = as_held(starting(Start::Pending(Found::AtTheLookBefore), Reclaiming { commits: 4, ..RUN }));
        assert!(breaks(&model, "a reader holds its snapshot", holds::a_reader_holds_its_snapshot));
    }

    /// The start the first design had, and LMDB has: load, store, check again. It holds what the mark holds. What
    /// it does not do is end: a commit inside each try has it begin again, for as long as commits land there.
    // holds: reclaim.no-reuse-under-holder
    #[test]
    fn a_reader_that_loads_stores_and_checks_again_holds_its_snapshot_too() {
        let model = starting(Start::LoadStoreRecheck, Reclaiming { commits: 4, ..RUN });
        let report = check(&model)
            .limit(30_000_000)
            .sometimes("pages are reused under a reader", holds::pages_are_reused_under_a_reader)
            .sometimes("a reader starts over", holds::a_reader_starts_over)
            .sometimes("a reader is refused", holds::a_reader_is_refused)
            .run();
        report.assert_holds();
        eprintln!("reclaim: load, store, check: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_reader_that_does_not_recheck_reads_reused_pages() {
        let model = as_held(starting(Start::LoadStoreRecheck, without(|rules| rules.reader_rechecks = false)));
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

    /// What the root loaded after holding does to the start. Each run that showed a rule of the start needed was
    /// of a reader that reads at the number its slot holds. One that loads the root once its slot holds a number
    /// reads a commit no older than the committed number was when anything now reused was let go, since a look
    /// reuses only what is older than the committed number as it begins: so without each of those rules it is
    /// still never given reused bytes. The rules now keep the number in the slot the commit read, which nothing
    /// else depends on, and a starting reader from beginning again; which of them the start needs is K7's to
    /// model (`docs/plan.md`, Open questions).
    #[test]
    fn with_the_root_loaded_after_holding_no_rule_of_the_start_is_what_keeps_a_read_whole() {
        let unsound_as_held = [
            starting(Start::Pending(Found::NotCounted), RUN),
            starting(Start::Pending(Found::AtTheLookBefore), Reclaiming { commits: 4, ..RUN }),
            starting(Start::LoadStoreRecheck, without(|rules| rules.reader_rechecks = false)),
            without(|rules| rules.given_is_taken_by_a_swap = false),
        ];
        for model in &unsound_as_held {
            let report = Check::new(model)
                .may_end(holds::at_rest)
                .limit(30_000_000)
                .always("no read returns reused bytes", holds::no_read_returns_reused_bytes)
                .always("a reader reads what is whole", holds::a_reader_reads_what_is_whole)
                .run();
            report.assert_holds();
            eprintln!("reclaim: {:?}, the root after holding: {} states", model.protocol.start, report.states);
        }
    }

    /// A reader that loads the root with the number reads what was newest then. A writer that finds its mark gives
    /// it the newest commit as it is at the look, which may be later, and the slot holds that: what the reader
    /// reads is held by nothing, and the writer's next look reuses it.
    #[test]
    fn a_root_loaded_with_the_number_is_held_by_nothing_once_a_writer_gives_a_later_one() {
        let model = without(|rules| rules.root = super::Root::WithTheNumber);
        assert!(breaks(
            &Reclaiming { commits: 4, ..model },
            "a reader holds its snapshot",
            holds::a_reader_holds_its_snapshot
        ));
    }

    /// A writer that stores the number before the root has a moment in which a reader holds the new number and
    /// loads the old root: what it reads is older than what it holds, and the next look reuses it.
    #[test]
    fn a_root_stored_after_its_number_is_read_by_a_reader_that_holds_the_next() {
        let model = without(|rules| rules.root_before_committed = false);
        assert!(breaks(
            &Reclaiming { commits: 4, ..model },
            "a reader holds its snapshot",
            holds::a_reader_holds_its_snapshot
        ));
    }

    /// A run that does not count: two readers, the writer committing and expiring for ever, and a snapshot two
    /// commits behind the newest not told from one further behind.
    const FOR_EVER: Reclaiming = Reclaiming { for_ever: Some(2), ..RUN };

    /// Whether a reader that starts and is not stopped for a lease's time is started, in every run that is fair
    /// to each reader and to the writer: each goes on being run while it has a step to take. A reader that is
    /// stopped that long may find itself expired and begin again, which is what a lease is for; so what is asked
    /// to come is that it has a snapshot or has been stopped. Fair to both readers, so that the other going round is not
    /// what keeps the first from its snapshot; and to the writer, so that commits do go on.
    fn a_reader_that_starts_is_started(model: &Reclaiming) -> Check<'_, Reclaiming> {
        Check::new(model)
            .fair(|action| action.reader() == Some(0))
            .fair(|action| action.reader() == Some(1))
            .fair(super::Action::is_the_writers)
            .leads_to("a reader that starts is started", holds::the_first_reader_is_starting, |state| {
                holds::the_first_reader_has_started(state) || holds::the_first_reader_has_stalled(state)
            })
            .limit(30_000_000)
    }

    /// The round a reader goes without ever having a snapshot, if there is one.
    fn never_started(name: &str, model: &Reclaiming) -> Vec<super::Action> {
        let report = a_reader_that_starts_is_started(model).run();
        match &report.finding {
            Finding::Never { property, round, trace } => {
                assert_eq!(*property, "a reader that starts is started");
                eprintln!(
                    "reclaim: {name}: never started, after {} steps and then round {} for ever",
                    trace.steps.len(),
                    round.len()
                );
                round.iter().map(|step| step.0).collect()
            }
            _ => panic!("{name}: {report}"),
        }
    }

    // holds: reader.starts
    #[test]
    fn a_reader_that_starts_has_its_snapshot_however_long_commits_go_on() {
        // Whatever the bound past which snapshots are not told apart: the answer is not one bound's.
        started_for_ever(&[2, 3]);
    }

    // holds: reader.starts
    #[test]
    #[ignore = "24.9 million states, 4 GB: the nightly's long job runs it"]
    fn a_reader_that_starts_has_its_snapshot_however_long_commits_go_on_told_apart_to_four_behind() {
        started_for_ever(&[4]);
    }

    fn started_for_ever(bounds: &[u8]) {
        for &far in bounds {
            // And the run is one in which a writer does give a reader its snapshot, readers are expired and
            // refused, and everything older than the holders is reused, again and again.
            let model = Reclaiming { for_ever: Some(far), ..RUN };
            let report = a_reader_that_starts_is_started(&model)
                .sometimes("a writer gives a reader its snapshot", holds::a_writer_gives_a_reader_its_snapshot)
                .sometimes("a reader is refused", holds::a_reader_is_refused)
                .sometimes("everything older is reused", holds::everything_older_is_reused)
                .sometimes("a starting reader is expired", holds::a_starting_reader_is_expired)
                .sometimes(
                    "a given slot is expired between the seeing and the taking",
                    holds::a_given_slot_is_expired_between_the_seeing_and_the_taking,
                )
                .run();
            report.assert_holds();
            eprintln!(
                "reclaim: for ever, told apart to {far} behind: {} states, depth {}",
                report.states, report.depth
            );
        }
    }

    /// With no lease of its own, a slot a writer gave is expired as soon as a commit has put it behind: the writer
    /// gives a starting reader a snapshot, commits, and marks the slot before the reader has looked. The reader
    /// finds itself expired and begins again, and that can be every time, though it was never stopped.
    #[test]
    fn a_given_slot_with_no_lease_of_its_own_keeps_a_reader_that_never_stops_starting_for_ever() {
        let model = Reclaiming { protocol: Protocol { given_has_a_lease: false, ..Protocol::DESIGN }, ..FOR_EVER };
        let round = never_started("no lease on a given slot", &model);
        assert!(!round.iter().any(|action| matches!(action, super::Action::Stall(_))), "{round:?}");
        assert!(round.iter().any(|action| matches!(action, super::Action::Expire(0))), "{round:?}");
        assert!(round.iter().any(|action| matches!(action, super::Action::Pend(0))), "{round:?}");
    }

    /// A reader that loads, stores and checks again is sound, and a commit inside each try keeps it trying.
    #[test]
    fn a_reader_that_loads_stores_and_checks_again_can_go_on_starting_for_ever() {
        let round = never_started("load, store, check", &starting(Start::LoadStoreRecheck, FOR_EVER));
        assert!(round.iter().any(|action| matches!(action, super::Action::Commit(_))), "{round:?}");
        assert!(round.iter().any(|action| matches!(action, super::Action::Recheck(0))), "{round:?}");
    }

    /// A reader that takes what it was given with a store that does not look puts its word over the writer's
    /// mark: it reads at a snapshot the writer has told it is gone, and whose pages the writer then reuses.
    #[test]
    fn a_given_snapshot_taken_without_looking_is_read_after_it_was_expired() {
        let model = as_held(without(|protocol| protocol.given_is_taken_by_a_swap = false));
        assert!(breaks(
            &Reclaiming { commits: 4, ..model },
            "a reader holds its snapshot",
            holds::a_reader_holds_its_snapshot
        ));
    }

    /// The stall is what is asked past, and only that: asked whether a reader that starts is started with no
    /// allowance for one that was stopped, the answer is never, by a round in which it is stopped every time.
    #[test]
    fn a_reader_stopped_for_a_lease_every_time_it_is_given_a_snapshot_is_never_started() {
        let report = Check::new(&FOR_EVER)
            .limit(30_000_000)
            .fair(|action| action.reader() == Some(0))
            .fair(|action| action.reader() == Some(1))
            .fair(super::Action::is_the_writers)
            .leads_to(
                "a reader that starts is started, stopped or not",
                holds::the_first_reader_is_starting,
                holds::the_first_reader_has_started,
            )
            .run();
        let Finding::Never { round, .. } = &report.finding else { panic!("{report}") };
        assert!(round.iter().any(|(action, _)| matches!(action, super::Action::Stall(0))), "{round:?}");
        assert!(round.iter().any(|(action, _)| matches!(action, super::Action::Expire(0))), "{round:?}");
    }

    /// No reader holds a snapshot back past its lease, a starting one among them: whenever the writer is
    /// choosing whom to expire and may expire one more, it may expire every reader whose slot is behind the
    /// newest commit and whose lease has run out. For a slot the reader holds that is any slot behind; for one
    /// it was given and has not seen, one whose reader has been stopped a lease's time.
    // holds: reader.lease-bounds-what-is-held
    #[test]
    fn a_slot_behind_whose_lease_has_run_out_can_always_be_expired() {
        use crate::explore::Parted;
        let model = Reclaiming { commits: 4, ..RUN };
        let expirable = |state: &State| {
            let system = &state.system;
            let super::Writer::Marking { doomed } = system.writer else { return true };
            let actions = model.actions(system, &state.spent);
            (0..model.readers).filter(|reader| doomed & (1 << reader) == 0).all(|reader| {
                let ran_out = match system.slots[reader] {
                    super::Slot::Holding(snapshot) => snapshot < system.committed,
                    super::Slot::Given(snapshot) => snapshot < system.committed && system.stalled & (1 << reader) != 0,
                    _ => false,
                };
                let may = state.spent.expiries < model.expiries;
                !(ran_out && may)
                    || actions.iter().any(|action| matches!(action, super::Action::Expire(at) if *at == reader))
            })
        };
        let report = check(&model)
            .limit(30_000_000)
            .always("a slot behind whose lease has run out can be expired", expirable)
            .sometimes("a starting reader is expired", holds::a_starting_reader_is_expired)
            .run();
        report.assert_holds();
    }
}
