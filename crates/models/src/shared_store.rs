//! A hold's readers sharing one open page store, opened once for an attachment, where each read opened one of
//! its own (`docs/design.md`, Readers).
//!
//! A store opened once outlives the snapshots read through it: other processes write the file, grow it, give its
//! pages out again and cut it short meanwhile, and a reader that has expired goes on reading pages that are no longer
//! what its snapshot had. Five rules are asked of it:
//!
//! - **The store's end follows the file.** A read of a page at or past the end the store knew measures the file and
//!   raises the end, never lowering it. Without the rule a reader of a commit newer than the store is refused a page
//!   that commit reaches.
//! - **A reading store poisons nothing.** What a read finds wrong is answered for that read, and the reader's check
//!   after it decides what the reader is answered: a reader whose hold is confirmed and of the attachment there is is
//!   answered the damage, and any other is expired, or goes round again if its hold was never confirmed. Each read
//!   opened a store of its own before, so damage refused only the reads that reached it, and a shared store keeps
//!   that. Without the rule a live reader that meets a page written wrong refuses every reader of its attachment
//!   after it, of pages not written wrong.
//! - **Only a live reader poisons.** Of a store that poisons: what a read finds wrong poisons only if its reader is
//!   live at its check. Without the rule an expired reader that copied a page part-way through being written, or
//!   one punched to zeros, poisons every reader's store. A store that poisons nothing asks nothing of this rule.
//! - **Belief is by content.** The store keeps, for a page, the checksum it summed whole, and spares the sum only of
//!   a read whose parent names that checksum. Without the rule, belief by the page's number, a page written wrong at a
//!   number used again is answered unsummed to a live reader, its header being right.
//! - **A store for each attachment.** A recovery expires every reader; the process attaches again and opens a store,
//!   and a reader of the old attachment keeps the old one. Without the rule, of a store that poisons, a store
//!   poisoned before the recovery refuses every reader after it. A store that poisons nothing asks it only for what it
//!   believes and how far it knows the file, which a recovery leaves right.
//!
//! A fifth is asked of a read's check:
//!
//! - **The check reads the slot.** A reader is live at its check if its hold was confirmed, its slot holds its commit
//!   still, and it read under the attachment there is. Without the rule, a check that remembers that its hold was
//!   confirmed answers a reader whose lease ran out the damage it copied from a page given out again, which is not
//!   written wrong: it is expired.
//!
//! So a reader is expired in one of three ways: by a recovery, which has the process attach again (its attachment is
//! not the one there is); by its lease, which a writer that finds the slot stale empties, giving out what it held;
//! and by never having its hold confirmed, where what it read the root of was freed before its slot held it.
//!
//! What is not a rule but is held: a live reader never reads past the end of the file, since a cut takes only free
//! pages and a page a live holder reaches waits, and is never free.
//!
//! Two of the properties are of a store that poisons: that one is poisoned only by a page written wrong, and that no
//! reader is refused by a poison of an attachment before its own. With the design they cannot fail, since nothing
//! poisons; they are kept for the runs that have a store poison, which show what the rules of poison are for.
//!
//! A page's checksum here is its commit, so no two writes share one. In the code a parent's entry for a child
//! (`Child`) names the child's checksum and its stamp, the commit that wrote it, and R1 keys belief on the two: that
//! is what makes it so there. Keyed on the checksum alone, a page written wrong at a place used again would be spared
//! its sum once in 2^32 times.
//!
//! The model: a tree of one page, each commit writing it anew at a free place or one past the end of the file, as a
//! write that may be seen part-way, and that may be written wrong (its header right, its body not); a place freed once
//! no slot of the attachment there is holds the commit that had it, then punched or cut from the end; two readers,
//! each reading the newest commit's root, marking its slot, confirming its hold, copying the page and checking; and a
//! recovery, which expires the readers, mends what was written wrong and has the process attach again. A page's
//! checksum is its commit, and its bytes are whole or not.
//!
//! The bounds, and what each run covers. Two readers and three places throughout. A fault, an expiry and a recovery
//! together pass the 20M-state limit at three commits and three reads, so at those bounds the design runs with two
//! of the three at a time, and each pair is together in a run; all three are together at three commits and two reads,
//! where one reader's read has all three in it; and four commits and four reads run with none of them. The pairs are
//! not the whole: what needs all three and a third read is not run.
//!
//! What it leaves out: the tree's levels, each page of which is read as this one is; a page that rots after it was
//! summed, which a store that believes it does not sum again, as the writer's store does not (`verify` and a
//! checkpoint read with sums): what is held is that a page is summed once at what it holds and not again while it is
//! believed, and not that no read is answered from bytes unsummed; and the writer's own store, which moves its end
//! under the writer lock.

use crate::explore::{Parted, Whole};

/// The rules, one field each. [`Protocol::DESIGN`] is all of them.
#[derive(Clone, Copy, Debug)]
pub struct Protocol {
    /// A read past the end the store knew measures the file. Without it, the end is the file's when it opened.
    pub the_end_follows_the_file: bool,
    /// What a read finds wrong poisons the store, by the rule of who poisons. Off in the design: a reading store
    /// poisons nothing.
    pub a_reading_store_poisons: bool,
    /// What a read finds wrong poisons only if its reader is live. Without it, any reader's does.
    pub only_a_live_reader_poisons: bool,
    /// A read is spared its sum only where the checksum summed is the one its parent names. Without it, where the
    /// page's number was summed at all.
    pub belief_is_by_content: bool,
    /// A recovery has the process open a store of its own for the attachment after it. Without it, the one store
    /// lives on.
    pub a_store_for_each_attachment: bool,
    /// A read's check takes its reader to be live only if its slot holds its commit still. Without it, the check
    /// remembers that the hold was confirmed.
    pub the_check_reads_the_slot: bool,
}

impl Protocol {
    /// All five, and a reading store that poisons nothing.
    pub const DESIGN: Protocol = Protocol {
        the_end_follows_the_file: true,
        a_reading_store_poisons: false,
        only_a_live_reader_poisons: true,
        belief_is_by_content: true,
        a_store_for_each_attachment: true,
        the_check_reads_the_slot: true,
    };
}

/// The store, its readers and the file, and how much may happen to them.
#[derive(Clone, Copy, Debug)]
pub struct Shared {
    /// The rules in force.
    pub protocol: Protocol,
    /// Commits made in the run.
    pub commits: u8,
    /// Reads begun in the run.
    pub reads: u8,
    /// Pages written wrong in the run.
    pub faults: u8,
    /// Recoveries in the run.
    pub recoveries: u8,
    /// Leases run out in the run.
    pub expiries: u8,
}

/// How many places the file may have.
const PLACES: usize = 3;
/// How many readers the process has.
const READERS: usize = 2;
/// How many commits may be had of: the first, and as many again as a run makes, at most.
const COMMITS: usize = 6;
/// No place.
const NOWHERE: u8 = u8::MAX;

/// What a place of the file holds: a commit's page, by the commit, whole or not, and if not, written wrong or only
/// part-way. Of no commit, it is zeros.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Cell {
    version: u8,
    whole: bool,
    /// Written to the end, and wrong: its header right and its body not.
    wrong: bool,
}

/// What a place holds that was never written, or was punched.
const ZEROS: Cell = Cell { version: 0, whole: false, wrong: false };

/// A store opened over the file.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Store {
    /// The end it knows: places at or past it it has not measured.
    end: u8,
    /// For each place, what it believes was summed whole there: by content, the commit; by number, any commit.
    believed: [u8; PLACES],
    /// The attachment whose reader poisoned it, if one did.
    poisoned: Option<u8>,
}

impl Store {
    fn open(len: u8) -> Store {
        Store { end: len, believed: [0; PLACES], poisoned: None }
    }
}

/// What a copy came to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Outcome {
    /// The page, held to what its parent says.
    Page(Cell),
    /// A page that is not whole, or not the child its parent names; `wrong` if it was a page written wrong.
    Damaged { wrong: bool },
    /// A place past the end the store knows, which it did not measure.
    NoRoom,
    /// A place past the end of the file.
    PastTheEnd,
    /// The store was poisoned.
    Poisoned,
}

/// Where a reader is in a read.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Reading {
    Idle,
    /// It has read the newest commit's root: the commit, and where its page is.
    Seen {
        commit: u8,
        place: u8,
    },
    /// Its slot holds the commit.
    Marked {
        commit: u8,
        place: u8,
    },
    /// Its hold is confirmed.
    Held {
        commit: u8,
        place: u8,
    },
    /// It has copied the page of a commit, from a hold confirmed or not, and its sum was spared or not.
    Copied {
        commit: u8,
        confirmed: bool,
        spared: bool,
        outcome: Outcome,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
struct Reader {
    reading: Reading,
    /// The commit its slot holds.
    slot: Option<u8>,
    /// The attachment it read under.
    attachment: u8,
}

/// Where the writer is in a commit.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Writing {
    Idle,
    /// Its page is being written at a place: part of it is there.
    Part {
        place: u8,
        version: u8,
    },
    /// Its page is written, wrong or not, and not yet published.
    Written {
        place: u8,
        version: u8,
    },
}

/// One thing that can happen.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Action {
    /// A reader reads the newest commit's root, under the attachment there is.
    Begins(usize),
    /// It marks its slot with that commit.
    Marks(usize),
    /// It confirms its hold, or goes round again if what it read the root of was freed before its slot held it.
    Confirms(usize),
    /// It copies the page through its store, from a hold confirmed or not.
    Copies(usize),
    /// It checks, and is answered or expired; what it found wrong poisons, by the rule.
    Checks(usize),
    /// The writer takes a place for its page: a free one, or one past the end of the file.
    Takes(u8),
    /// It finishes writing its page, whole or wrong.
    Finishes {
        /// Its body not what its header says.
        wrong: bool,
    },
    /// It publishes its commit.
    Publishes,
    /// What a commit had is free.
    Frees(u8),
    /// A free place is punched, and reads as zeros.
    Punches(u8),
    /// The file is cut short by its last place, which is free.
    Cuts,
    /// A recovery: what was written wrong is made again, every reader expires, and the process attaches again.
    Recovers,
    /// A reader's lease runs out: a writer that finds its slot stale empties it, and what it held may be given out.
    Expires(usize),
}

/// The file, the writer, the stores and the readers.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct System {
    file: [Cell; PLACES],
    len: u8,
    /// Where each commit's page is, while it is had.
    at: [u8; COMMITS],
    newest: u8,
    /// The free places, a bit each.
    free: u8,
    writer: Writing,
    generation: u8,
    stores: [Store; 2],
    readers: [Reader; READERS],
}

/// What the checks keep.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Ghost {
    /// A live reader was answered a page that is not whole, or not its snapshot's.
    answered_wrong: bool,
    /// A live reader was refused a page for want of room.
    refused_for_room: bool,
    /// A live reader read past the end of the file.
    read_past_the_end: bool,
    /// A store was poisoned with no page written wrong.
    poisoned_with_nothing_wrong: bool,
    /// A reader was refused by a poison of an attachment before its own.
    refused_by_an_earlier_poison: bool,
    /// A live reader was answered damage, or a poison, where its page is not written wrong.
    refused_a_page_not_written_wrong: bool,
    /// Which readers have been answered damage live, a bit for each store and reader: what a later read in the same
    /// store is answered after it is what a run must sometimes show.
    answered_damage: u8,
    /// What the step that reached the state did, of what a run must sometimes do.
    seen: Seen,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
struct Seen {
    answered_live: bool,
    read_where_another_commit_was_believed: bool,
    expired_found_damage: bool,
    went_round: bool,
    read_after_a_recovery: bool,
    raised_the_end: bool,
    answered_live_with_its_sum_spared: bool,
    cut_under_an_older_snapshot: bool,
    expired_read_past_the_end: bool,
    read_zeros_punched: bool,
    expired_between_its_copy_and_its_check: bool,
    an_earlier_attachment_read_after_another: bool,
    answered_live_after_a_recovery: bool,
    expired_by_its_lease_found_damage: bool,
    copied_whole_and_then_expired: bool,
    lease_ran_out_between_a_copy_and_its_check: bool,
    expired_copied_a_page_written_wrong: bool,
    all_three: bool,
    answered_its_page_after_another_was_answered_damage: bool,
}

/// How much of the run's bounds is spent.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Spent {
    commits: u8,
    reads: u8,
    faults: u8,
    recoveries: u8,
    expiries: u8,
}

/// The whole of a state.
pub type State = Whole<System, Ghost, Spent>;

fn bit(place: u8) -> u8 {
    1 << place
}

impl Shared {
    fn store_of(&self, reader: &Reader) -> usize {
        if self.protocol.a_store_for_each_attachment { usize::from(reader.attachment) } else { 0 }
    }

    /// Copy the page a reader means to read, through its store: what the store believes and how far it knows the
    /// file change as they would.
    fn copy(&self, system: &mut System, reader: usize, commit: u8, place: u8) -> (Outcome, bool) {
        let file = system.file;
        let len = system.len;
        let store = &mut system.stores[self.store_of(&system.readers[reader])];
        if store.poisoned.is_some() {
            return (Outcome::Poisoned, false);
        }
        if place >= store.end && self.protocol.the_end_follows_the_file {
            store.end = store.end.max(len);
        }
        if place >= store.end {
            return (if self.protocol.the_end_follows_the_file { Outcome::PastTheEnd } else { Outcome::NoRoom }, false);
        }
        if place >= len {
            return (Outcome::PastTheEnd, false);
        }
        let cell = file[usize::from(place)];
        // What the store believes is of what lies at the place, whoever asked: a reader expired or not, of any commit.
        let believed = store.believed[usize::from(place)];
        let spared = if self.protocol.belief_is_by_content { believed == commit } else { believed != 0 };
        if !spared {
            if !cell.whole || cell.version == 0 {
                return (Outcome::Damaged { wrong: cell.wrong }, false);
            }
            store.believed[usize::from(place)] = cell.version;
        }
        // The header is held to what the parent names, summed or not.
        if cell.version != commit {
            return (Outcome::Damaged { wrong: cell.wrong }, spared);
        }
        (Outcome::Page(cell), spared)
    }

    /// Whether a reader that copied `commit` from a hold `confirmed` or not is live at its check.
    fn live(&self, system: &System, reader: &Reader, commit: u8, confirmed: bool) -> bool {
        let held = !self.protocol.the_check_reads_the_slot || reader.slot == Some(commit);
        confirmed && held && reader.attachment == system.generation
    }

    fn held_by_a_slot(system: &System, commit: u8) -> bool {
        system.readers.iter().any(|reader| reader.slot == Some(commit) && reader.attachment == system.generation)
    }
}

impl Parted for Shared {
    type System = System;
    type Ghost = Ghost;
    type Spent = Spent;
    type Action = Action;

    fn initial(&self) -> Vec<State> {
        let mut at = [NOWHERE; COMMITS];
        at[1] = 0;
        let system = System {
            file: [Cell { version: 1, whole: true, wrong: false }, ZEROS, ZEROS],
            len: 1,
            at,
            newest: 1,
            free: 0,
            writer: Writing::Idle,
            generation: 0,
            stores: [Store::open(1); 2],
            readers: [Reader { reading: Reading::Idle, slot: None, attachment: 0 }; READERS],
        };
        vec![Whole { system, ghost: Ghost::default(), spent: Spent::default() }]
    }

    fn actions(&self, system: &System, spent: &Spent) -> Vec<Action> {
        let mut actions = Vec::new();
        for (at, reader) in system.readers.iter().enumerate() {
            match reader.reading {
                Reading::Idle if spent.reads < self.reads => actions.push(Action::Begins(at)),
                Reading::Idle => {}
                Reading::Seen { .. } => {
                    actions.push(Action::Marks(at));
                    actions.push(Action::Copies(at));
                }
                Reading::Marked { .. } => {
                    actions.push(Action::Confirms(at));
                    actions.push(Action::Copies(at));
                }
                Reading::Held { .. } => actions.push(Action::Copies(at)),
                Reading::Copied { .. } => actions.push(Action::Checks(at)),
            }
            if reader.slot.is_some() && spent.expiries < self.expiries {
                actions.push(Action::Expires(at));
            }
        }
        match system.writer {
            Writing::Idle => {
                if spent.commits < self.commits {
                    for place in 0..system.len {
                        if system.free & bit(place) != 0 {
                            actions.push(Action::Takes(place));
                        }
                    }
                    if usize::from(system.len) < PLACES {
                        actions.push(Action::Takes(system.len));
                    }
                }
                if spent.recoveries < self.recoveries {
                    actions.push(Action::Recovers);
                }
            }
            Writing::Part { .. } => {
                actions.push(Action::Finishes { wrong: false });
                if spent.faults < self.faults {
                    actions.push(Action::Finishes { wrong: true });
                }
            }
            Writing::Written { .. } => actions.push(Action::Publishes),
        }
        for commit in 1..system.newest {
            if system.at[usize::from(commit)] != NOWHERE && !Self::held_by_a_slot(system, commit) {
                actions.push(Action::Frees(commit));
            }
        }
        for place in 0..system.len {
            if system.free & bit(place) != 0 && system.file[usize::from(place)] != ZEROS {
                actions.push(Action::Punches(place));
            }
        }
        if system.len > 1 && system.free & bit(system.len - 1) != 0 {
            actions.push(Action::Cuts);
        }
        actions
    }

    fn step(&self, system: &System, action: &Action) -> System {
        let mut system = system.clone();
        match *action {
            Action::Begins(at) => {
                let commit = system.newest;
                let place = system.at[usize::from(commit)];
                system.readers[at] =
                    Reader { reading: Reading::Seen { commit, place }, slot: None, attachment: system.generation };
            }
            Action::Marks(at) => {
                if let Reading::Seen { commit, place } = system.readers[at].reading {
                    system.readers[at].slot = Some(commit);
                    system.readers[at].reading = Reading::Marked { commit, place };
                }
            }
            Action::Confirms(at) => {
                if let Reading::Marked { commit, place } = system.readers[at].reading {
                    // What it read the root of is still had: what its slot holds is not given out from here.
                    if system.at[usize::from(commit)] == place {
                        system.readers[at].reading = Reading::Held { commit, place };
                    } else {
                        system.readers[at] = Reader { reading: Reading::Idle, slot: None, ..system.readers[at] };
                    }
                }
            }
            Action::Copies(at) => {
                let (commit, place, confirmed) = match system.readers[at].reading {
                    Reading::Seen { commit, place } | Reading::Marked { commit, place } => (commit, place, false),
                    Reading::Held { commit, place } => (commit, place, true),
                    _ => unreachable!("a reader copies what it read the root of"),
                };
                let (outcome, spared) = self.copy(&mut system, at, commit, place);
                system.readers[at].reading = Reading::Copied { commit, confirmed, spared, outcome };
            }
            Action::Checks(at) => {
                let reader = system.readers[at];
                let Reading::Copied { commit, confirmed, outcome, .. } = reader.reading else {
                    unreachable!("a reader checks what it copied")
                };
                let live = self.live(&system, &reader, commit, confirmed);
                if self.protocol.a_reading_store_poisons
                    && matches!(outcome, Outcome::Damaged { .. } | Outcome::PastTheEnd)
                    && (live || !self.protocol.only_a_live_reader_poisons)
                {
                    let store = self.store_of(&reader);
                    system.stores[store].poisoned.get_or_insert(reader.attachment);
                }
                system.readers[at] = Reader { reading: Reading::Idle, slot: None, ..reader };
            }
            Action::Takes(place) => {
                if place == system.len {
                    system.len += 1;
                }
                system.free &= !bit(place);
                let version = system.newest + 1;
                system.file[usize::from(place)] = Cell { version, whole: false, wrong: false };
                system.writer = Writing::Part { place, version };
            }
            Action::Finishes { wrong } => {
                if let Writing::Part { place, version } = system.writer {
                    system.file[usize::from(place)].whole = !wrong;
                    system.file[usize::from(place)].wrong = wrong;
                    system.writer = Writing::Written { place, version };
                }
            }
            Action::Publishes => {
                if let Writing::Written { place, version } = system.writer {
                    system.newest = version;
                    system.at[usize::from(version)] = place;
                    system.writer = Writing::Idle;
                }
            }
            Action::Frees(commit) => {
                let place = system.at[usize::from(commit)];
                system.at[usize::from(commit)] = NOWHERE;
                system.free |= bit(place);
            }
            Action::Punches(place) => system.file[usize::from(place)] = ZEROS,
            Action::Cuts => {
                system.len -= 1;
                system.free &= !bit(system.len);
                system.file[usize::from(system.len)] = ZEROS;
            }
            Action::Recovers => {
                // What was written wrong is made again from the journal; every reader is expired, and the process
                // attaches again.
                for place in system.at {
                    if place != NOWHERE {
                        system.file[usize::from(place)] =
                            Cell { whole: true, wrong: false, ..system.file[usize::from(place)] };
                    }
                }
                system.generation += 1;
                if self.protocol.a_store_for_each_attachment {
                    system.stores[usize::from(system.generation)] = Store::open(system.len);
                }
            }
            Action::Expires(at) => system.readers[at].slot = None,
        }
        system
    }

    fn note(&self, ghost: &Ghost, before: &System, action: &Action, after: &System) -> Ghost {
        // What was seen is of the step alone: a state that a step reached it in is reached, and kept, it would be had
        // again with every other mark it might carry.
        let mut ghost = Ghost { seen: Seen::default(), ..*ghost };
        match *action {
            Action::Copies(at) => {
                let reader = after.readers[at];
                let store = before.stores[self.store_of(&reader)];
                if let Reading::Seen { commit, place }
                | Reading::Marked { commit, place }
                | Reading::Held { commit, place } = before.readers[at].reading
                {
                    let believed = store.believed.get(usize::from(place)).copied().unwrap_or(0);
                    ghost.seen.read_where_another_commit_was_believed |= believed != 0 && believed != commit;
                }
                ghost.seen.raised_the_end |= after.stores[self.store_of(&reader)].end > store.end;
                if let (Reading::Copied { outcome: Outcome::Poisoned, .. }, Some(by)) = (reader.reading, store.poisoned)
                {
                    ghost.refused_by_an_earlier_poison |= by < reader.attachment;
                }
                ghost.seen.read_after_a_recovery |= reader.attachment > 0;
                ghost.seen.an_earlier_attachment_read_after_another |= reader.attachment < before.generation;
                if let Reading::Seen { place, .. } | Reading::Marked { place, .. } | Reading::Held { place, .. } =
                    before.readers[at].reading
                {
                    ghost.seen.read_zeros_punched |= place < before.len && before.file[usize::from(place)] == ZEROS;
                }
            }
            Action::Checks(at) => {
                let reader = before.readers[at];
                let Reading::Copied { commit, confirmed, spared, outcome } = reader.reading else { return ghost };
                let live = self.live(before, &reader, commit, confirmed);
                // Expired by its lease: confirmed, of the attachment there is, its slot emptied.
                let lease = confirmed && reader.attachment == before.generation && reader.slot != Some(commit);
                // A live reader's page is where its commit is, held by its slot: it is refused only if that page was
                // written wrong.
                let store = self.store_of(&reader);
                let mine: u8 = 1 << (store * READERS + at);
                if live && matches!(outcome, Outcome::Damaged { .. } | Outcome::Poisoned) {
                    let place = before.at[usize::from(commit)];
                    let cell = (place != NOWHERE).then(|| before.file[usize::from(place)]);
                    let wrong = cell.is_some_and(|cell| cell.version == commit && cell.wrong);
                    ghost.refused_a_page_not_written_wrong |= !wrong;
                }
                if live && matches!(outcome, Outcome::Damaged { .. }) {
                    ghost.answered_damage |= mine;
                }
                if live && matches!(outcome, Outcome::Page(_)) {
                    let others = (((1 << READERS) - 1) << (store * READERS)) & !mine;
                    ghost.seen.answered_its_page_after_another_was_answered_damage |=
                        ghost.answered_damage & others != 0;
                }
                match outcome {
                    Outcome::Page(cell) if live => {
                        ghost.answered_wrong |= !cell.whole;
                        ghost.seen.answered_live = true;
                        ghost.seen.answered_live_with_its_sum_spared |= spared;
                        ghost.seen.answered_live_after_a_recovery |= reader.attachment > 0;
                    }
                    Outcome::Page(_) => ghost.seen.copied_whole_and_then_expired |= lease,
                    Outcome::NoRoom if live => ghost.refused_for_room = true,
                    Outcome::PastTheEnd if live => ghost.read_past_the_end = true,
                    Outcome::Damaged { .. } | Outcome::PastTheEnd if !live => {
                        ghost.seen.expired_found_damage = true;
                        ghost.seen.expired_copied_a_page_written_wrong |= outcome == Outcome::Damaged { wrong: true };
                        ghost.seen.expired_read_past_the_end |= outcome == Outcome::PastTheEnd;
                        ghost.seen.expired_by_its_lease_found_damage |= lease;
                        // A fault, an expiry and a recovery in one reader's read: it copied a page written wrong, its
                        // lease ran out, and the process attached again before it checked.
                        ghost.seen.all_three |= confirmed
                            && reader.slot != Some(commit)
                            && reader.attachment < before.generation
                            && outcome == Outcome::Damaged { wrong: true };
                    }
                    _ => {}
                }
                let poisoned_now =
                    (0..2).any(|at| before.stores[at].poisoned.is_none() && after.stores[at].poisoned.is_some());
                if poisoned_now {
                    // Rightly only where the page its reader's snapshot names is that commit's, written wrong: by the
                    // page and the reader, and not by whether anything anywhere was written wrong.
                    let place = before.at[usize::from(commit)];
                    let cell = (place != NOWHERE).then(|| before.file[usize::from(place)]);
                    let wrong = cell.is_some_and(|cell| cell.version == commit && cell.wrong);
                    ghost.poisoned_with_nothing_wrong |= !wrong;
                }
            }
            Action::Confirms(at) => {
                ghost.seen.went_round |= after.readers[at].reading == Reading::Idle;
            }
            Action::Expires(at) => {
                ghost.seen.lease_ran_out_between_a_copy_and_its_check |=
                    matches!(before.readers[at].reading, Reading::Copied { .. });
            }
            Action::Cuts => {
                let older = |reader: &Reader| {
                    reader.attachment == before.generation && reader.slot.is_some_and(|commit| commit < before.newest)
                };
                ghost.seen.cut_under_an_older_snapshot |= before.readers.iter().any(older);
            }
            Action::Recovers => {
                let copied = |reader: &Reader| {
                    matches!(reader.reading, Reading::Copied { confirmed: true, .. })
                        && reader.attachment == before.generation
                };
                ghost.seen.expired_between_its_copy_and_its_check |= before.readers.iter().any(copied);
            }
            _ => {}
        }
        ghost
    }

    fn spend(&self, spent: &Spent, action: &Action) -> Spent {
        let mut spent = *spent;
        match action {
            Action::Begins(_) => spent.reads += 1,
            Action::Takes(_) => spent.commits += 1,
            Action::Finishes { wrong: true } => spent.faults += 1,
            Action::Recovers => spent.recoveries += 1,
            Action::Expires(_) => spent.expiries += 1,
            _ => {}
        }
        spent
    }
}

/// What a check holds of a state.
pub mod holds {
    use super::{Reading, State, Writing};

    /// A live reader is answered only a whole page, its snapshot's.
    pub fn a_live_reader_is_answered_only_whole_pages(state: &State) -> bool {
        !state.ghost.answered_wrong
    }

    /// A live reader is never refused a page for want of room.
    pub fn a_live_reader_is_never_refused_for_room(state: &State) -> bool {
        !state.ghost.refused_for_room
    }

    /// A live reader never reads past the end of the file.
    pub fn a_live_reader_never_reads_past_the_end(state: &State) -> bool {
        !state.ghost.read_past_the_end
    }

    /// A store is poisoned only where a page was written wrong.
    pub fn a_store_is_poisoned_only_by_a_page_written_wrong(state: &State) -> bool {
        !state.ghost.poisoned_with_nothing_wrong
    }

    /// No reader is refused by a poison of an attachment before its own.
    pub fn no_reader_is_refused_by_an_earlier_poison(state: &State) -> bool {
        !state.ghost.refused_by_an_earlier_poison
    }

    /// A live reader whose page is not written wrong is answered its page, never damage or a poison, whatever was
    /// answered before it in the same store.
    pub fn a_live_reader_is_refused_only_a_page_written_wrong(state: &State) -> bool {
        !state.ghost.refused_a_page_not_written_wrong
    }

    /// Nothing is under way.
    pub fn at_rest(state: &State) -> bool {
        state.system.writer == Writing::Idle
            && state.system.readers.iter().all(|reader| reader.reading == Reading::Idle)
    }
}

#[cfg(test)]
mod tests {
    use super::{Protocol, Shared, State, holds};
    use crate::explore::{Check, Finding};

    fn check(model: &Shared) -> Check<'_, Shared> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(20_000_000)
            .always("a live reader is answered only whole pages", holds::a_live_reader_is_answered_only_whole_pages)
            .always("a live reader is never refused for room", holds::a_live_reader_is_never_refused_for_room)
            .always("a live reader never reads past the end", holds::a_live_reader_never_reads_past_the_end)
            .always(
                "a store is poisoned only by a page written wrong",
                holds::a_store_is_poisoned_only_by_a_page_written_wrong,
            )
            .always("no reader is refused by an earlier poison", holds::no_reader_is_refused_by_an_earlier_poison)
            .always(
                "a live reader is refused only a page written wrong",
                holds::a_live_reader_is_refused_only_a_page_written_wrong,
            )
    }

    /// The checks of a store that poisons, which refuses a live reader what follows damage in it: all but that a live
    /// reader is refused only a page written wrong, which such a store breaks by design. It is for the runs that show
    /// what the rules of poison are for.
    fn check_of_a_store_that_poisons(model: &Shared) -> Check<'_, Shared> {
        Check::new(model)
            .may_end(holds::at_rest)
            .limit(20_000_000)
            .always("a live reader is answered only whole pages", holds::a_live_reader_is_answered_only_whole_pages)
            .always("a live reader is never refused for room", holds::a_live_reader_is_never_refused_for_room)
            .always("a live reader never reads past the end", holds::a_live_reader_never_reads_past_the_end)
            .always(
                "a store is poisoned only by a page written wrong",
                holds::a_store_is_poisoned_only_by_a_page_written_wrong,
            )
            .always("no reader is refused by an earlier poison", holds::no_reader_is_refused_by_an_earlier_poison)
    }

    fn broken(model: &Shared) -> String {
        broken_by(check(model))
    }

    fn broken_by(check: Check<'_, Shared>) -> String {
        let report = check.run();
        match &report.finding {
            Finding::Broken { property, trace } => {
                eprintln!("shared store: broken: {property}, in {} steps", trace.steps.len());
                for (action, _) in &trace.steps {
                    eprintln!("shared store:   {action:?}");
                }
                (*property).to_string()
            }
            _ => report.to_string(),
        }
    }

    const RUN: Shared =
        Shared { protocol: Protocol::DESIGN, commits: 3, reads: 3, faults: 1, recoveries: 1, expiries: 1 };

    fn without(rule: impl FnOnce(&mut Protocol)) -> Shared {
        let mut protocol = Protocol::DESIGN;
        rule(&mut protocol);
        Shared { protocol, ..RUN }
    }

    /// The design with a store that poisons, and a rule of poison taken away.
    fn poisoning_without(rule: impl FnOnce(&mut Protocol)) -> Shared {
        without(|protocol| {
            protocol.a_reading_store_poisons = true;
            rule(protocol);
        })
    }

    fn seen(what: impl Fn(&super::Seen) -> bool) -> impl Fn(&State) -> bool {
        move |state: &State| what(&state.ghost.seen)
    }

    /// The design, with a fault, an expiry and a recovery, two of the three at a time: each pair of them is in a run.
    fn pair(faults: u8, expiries: u8, recoveries: u8) -> Shared {
        Shared { faults, expiries, recoveries, ..RUN }
    }

    /// What every run of the design reaches.
    fn design(model: &Shared) -> Check<'_, Shared> {
        check(model)
            .sometimes("a live reader is answered", seen(|seen| seen.answered_live))
            .sometimes(
                "a live reader is answered with its sum spared",
                seen(|seen| seen.answered_live_with_its_sum_spared),
            )
            .sometimes("a store's end is raised", seen(|seen| seen.raised_the_end))
            .sometimes("the file is cut under an older snapshot held", seen(|seen| seen.cut_under_an_older_snapshot))
            .sometimes("a page punched reads as zeros", seen(|seen| seen.read_zeros_punched))
            .sometimes("an expired reader finds damage", seen(|seen| seen.expired_found_damage))
            .sometimes("an expired reader reads past the end", seen(|seen| seen.expired_read_past_the_end))
    }

    // holds: reader.believes-what-it-summed
    // holds: reader.damage-refuses-what-reaches-it
    #[test]
    fn readers_sharing_a_store_are_answered_their_snapshots_and_damage_refuses_only_what_reaches_it() {
        let model = pair(1, 0, 1);
        let report = design(&model)
            .sometimes(
                "a page is read where another commit was believed",
                seen(|seen| seen.read_where_another_commit_was_believed),
            )
            .sometimes("a begin that lost the race goes round", seen(|seen| seen.went_round))
            .sometimes(
                "a live reader is answered its page after another was answered damage in its store",
                seen(|seen| seen.answered_its_page_after_another_was_answered_damage),
            )
            .sometimes("a reader reads after a recovery", seen(|seen| seen.read_after_a_recovery))
            .sometimes(
                "a reader expires by a recovery between its copy and its check",
                seen(|seen| seen.expired_between_its_copy_and_its_check),
            )
            .sometimes(
                "a reader of an earlier attachment reads after the process attached again",
                seen(|seen| seen.an_earlier_attachment_read_after_another),
            )
            .sometimes("a live reader is answered after a recovery", seen(|seen| seen.answered_live_after_a_recovery))
            .run();
        report.assert_holds();
        eprintln!("shared store, a fault and a recovery: {} states, depth {}", report.states, report.depth);
    }

    // holds: reader.believes-what-it-summed
    #[test]
    fn a_reader_whose_lease_runs_out_is_answered_expired() {
        let model = pair(0, 1, 1);
        let report = design(&model)
            .sometimes(
                "a reader expired by its lease finds damage and is answered expired",
                seen(|seen| seen.expired_by_its_lease_found_damage),
            )
            .sometimes(
                "a reader that copied a whole page and then expired is answered expired",
                seen(|seen| seen.copied_whole_and_then_expired),
            )
            .sometimes(
                "a lease runs out between a copy and its check",
                seen(|seen| seen.lease_ran_out_between_a_copy_and_its_check),
            )
            .sometimes("a live reader is answered after a recovery", seen(|seen| seen.answered_live_after_a_recovery))
            .run();
        report.assert_holds();
        eprintln!("shared store, an expiry and a recovery: {} states, depth {}", report.states, report.depth);
    }

    // holds: reader.believes-what-it-summed
    // holds: reader.damage-refuses-what-reaches-it
    #[test]
    fn a_reader_whose_lease_runs_out_over_a_page_written_wrong_is_answered_expired() {
        let model = pair(1, 1, 0);
        let report = design(&model)
            .sometimes(
                "an expired reader copies a page written wrong and is answered expired",
                seen(|seen| seen.expired_copied_a_page_written_wrong),
            )
            .sometimes(
                "a reader expired by its lease finds damage and is answered expired",
                seen(|seen| seen.expired_by_its_lease_found_damage),
            )
            .sometimes(
                "a live reader is answered its page after another was answered damage in its store",
                seen(|seen| seen.answered_its_page_after_another_was_answered_damage),
            )
            .run();
        report.assert_holds();
        eprintln!("shared store, a fault and an expiry: {} states, depth {}", report.states, report.depth);
    }

    /// All three of a fault, an expiry and a recovery, at bounds smaller than the pairs'.
    // holds: reader.believes-what-it-summed
    // holds: reader.damage-refuses-what-reaches-it
    #[test]
    fn a_reader_with_a_fault_an_expiry_and_a_recovery_all_in_its_read_is_answered_expired() {
        let model = Shared { commits: 3, reads: 2, faults: 1, expiries: 1, recoveries: 1, ..RUN };
        let report = design(&model)
            .sometimes(
                "a reader that copied a page written wrong, expired by its lease, checks after a recovery",
                seen(|seen| seen.all_three),
            )
            .run();
        report.assert_holds();
        eprintln!("shared store, all three: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_store_whose_end_is_fixed_refuses_a_live_reader_a_page_the_file_grew_to_hold() {
        let model = without(|rules| rules.the_end_follows_the_file = false);
        assert_eq!(broken(&model), "a live reader is never refused for room");
    }

    #[test]
    fn a_reading_store_that_poisons_refuses_a_live_reader_a_page_not_written_wrong() {
        let model = without(|rules| rules.a_reading_store_poisons = true);
        assert_eq!(broken(&model), "a live reader is refused only a page written wrong");
    }

    #[test]
    fn a_store_any_reader_poisons_is_poisoned_by_an_expired_one_with_nothing_wrong() {
        let model = poisoning_without(|rules| rules.only_a_live_reader_poisons = false);
        assert_eq!(
            broken_by(check_of_a_store_that_poisons(&model)),
            "a store is poisoned only by a page written wrong"
        );
    }

    #[test]
    fn a_store_that_believes_a_number_answers_a_page_written_wrong_there_unsummed() {
        let model = without(|rules| rules.belief_is_by_content = false);
        assert_eq!(broken(&model), "a live reader is answered only whole pages");
    }

    #[test]
    fn a_check_that_remembers_its_hold_was_confirmed_answers_damage_where_a_lease_ran_out() {
        let model = without(|rules| rules.the_check_reads_the_slot = false);
        assert_eq!(broken(&model), "a live reader is refused only a page written wrong");
    }

    /// Deeper into a place used again, the end raised and the file cut, with nothing written wrong and no recovery.
    // holds: reader.believes-what-it-summed
    #[test]
    fn with_nothing_written_wrong_readers_of_four_commits_are_answered_their_snapshots() {
        let model = Shared { commits: 4, reads: 4, faults: 0, recoveries: 0, expiries: 0, ..RUN };
        let report = check(&model)
            .sometimes(
                "a live reader is answered with its sum spared",
                seen(|seen| seen.answered_live_with_its_sum_spared),
            )
            .sometimes("the file is cut under an older snapshot held", seen(|seen| seen.cut_under_an_older_snapshot))
            .sometimes("a begin that lost the race goes round", seen(|seen| seen.went_round))
            .run();
        report.assert_holds();
        eprintln!("shared store, four commits: {} states, depth {}", report.states, report.depth);
    }

    #[test]
    fn a_store_kept_across_a_recovery_refuses_the_readers_after_it() {
        let model = poisoning_without(|rules| rules.a_store_for_each_attachment = false);
        assert_eq!(broken_by(check_of_a_store_that_poisons(&model)), "no reader is refused by an earlier poison");
    }
}
