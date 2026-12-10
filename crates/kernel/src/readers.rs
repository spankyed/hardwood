//! Reader slots: how a reader comes to hold a snapshot no writer reuses from under it, and how a writer looks at
//! what every reader holds.
//!
//! The protocol is `docs/design.md`'s (Concurrency, Readers), and the model of reclamation is its proof
//! (`reclaim.rs`, [`Protocol::DESIGN`]): a reader marks its slot pending, loads the committed number, and swaps the
//! mark for it; a writer that finds the mark gives the reader the newest commit, and the reader, its swap refused,
//! takes what it was given by a swap of the whole word, or begins again if the writer marked it expired between.
//! Here is how that is laid out in words, and how a lease is timed, which the model leaves out on purpose: any
//! reader behind the newest commit may be expired there at any time.
//!
//! [`Protocol::DESIGN`]: https://github.com/spankyed/hardwood/blob/master/crates/models/src/reclaim.rs
//!
//! **A slot is two words** of a block of the process's own ([`System::slots`]):
//!
//! | word | holds |
//! | --- | --- |
//! | 0 | the state, changed by a swap of the whole word: in its top two bits `00` for empty (0), pending (1) or expired (2), `10` for given and `11` for holding a snapshot, whose number is in the rest: its epoch's low 30 bits above its place |
//! | 1 | when the slot's lease began, in the system's milliseconds |
//!
//! **An epoch in 30 bits.** A held number's epoch is the newest that is not past the newest commit's and has
//! those low bits. A reader of the generation that is live holds a number of the session's epoch, or of the one
//! before if the session's places ran out: so it is the number it was. One of an older generation may be read as
//! another number. It holds nothing, since the generation expires it, and what is held back for it is only held
//! back. A whole epoch in the word would leave no room for the state, and 30 bits are a thousand million sessions,
//! which a database opened a hundred times a second for writing would run out of in four months.
//!
//! **When a lease began is stored before the swap that starts it**: by the reader before it marks its slot and
//! before it takes what it was given, and by the writer before it gives. So a writer that reads the state and then
//! the time never reads a time older than the state's: at worst one of the run before, which expires a reader
//! early, as the model allows. A writer marks expired only a holder behind the newest commit, and a reader that
//! starts again holds a number no older than the newest: so a writer's swap from what it read never marks a
//! reader that started after it read. A slot is given only by a writer, under the writer lock, so a given slot is
//! not given again while a writer looks at it.
//!
//! **A kept slot** is one whose lease began at [`KEPT`], the end of time: no writer marks it expired, so its
//! snapshot is held until its reader ends it or its process's lock goes, or a recovery moves the generation on. A
//! running backup is one (`docs/design.md`, Retained roots). The model has it among its runs, a reader behind the
//! newest being one that may be expired at any time or never. A writer that gives a pending slot stores when it gave,
//! but never over [`KEPT`], and by a swap from the time it read: the reader's own swap may have gone first, and the
//! slot be held, or ended and taken by a kept reader since. So a kept slot given its snapshot never runs out either,
//! which costs nothing: its reader is in its start, and takes it at once, and a dead process's slots go with its
//! lock.

use alloc::vec::Vec;

use hardwood_format::seq::Seq;

use crate::system::{Fault, Shared, System};

/// How many slots a block holds.
pub const SLOTS: usize = 32;

/// How many words a block is.
pub const WORDS: usize = 2 * SLOTS;

/// When a kept slot's lease began: never, for a writer's purpose, so its lease never runs out.
pub const KEPT: u64 = u64::MAX;

const TAG: u64 = 0b11 << 62;
const GIVEN: u64 = 0b10 << 62;
const HOLDING: u64 = 0b11 << 62;
const PENDING: u64 = 1;
const EXPIRED: u64 = 2;
const EPOCH: u64 = (1 << 30) - 1;

/// What a slot says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Slot {
    /// No reader.
    Empty,
    /// A reader is starting and has not said at which snapshot.
    Pending,
    /// The snapshot a writer gave a reader that was starting, which the reader has not taken yet.
    Given(Seq),
    /// The snapshot being read.
    Holding(Seq),
    /// Marked by a writer: what the reader read may be reused, and its next check refuses it.
    Expired,
}

impl Slot {
    /// The word it is.
    #[must_use]
    pub fn word(self) -> u64 {
        let number = |seq: Seq| (u64::from(seq.epoch()) & EPOCH) << 32 | u64::from(seq.place());
        match self {
            Slot::Empty => 0,
            Slot::Pending => PENDING,
            Slot::Expired => EXPIRED,
            Slot::Given(seq) => GIVEN | number(seq),
            Slot::Holding(seq) => HOLDING | number(seq),
        }
    }

    /// What a word says, its epoch taken as the newest that is not past `newest`'s and has its low bits. A word
    /// that is none of the states is expired: it is of no reader, and a writer marks it so.
    #[must_use]
    pub fn read(word: u64, newest: Seq) -> Slot {
        let seq = || {
            let low = ((word >> 32) & EPOCH) as u32;
            let newest = newest.epoch();
            let mut epoch = (newest & !(EPOCH as u32)) | low;
            if epoch > newest {
                // Of the run of 2^30 epochs before; one of an epoch before the first is of no reader there is.
                epoch = epoch.saturating_sub(1 << 30);
            }
            Seq::new(epoch, word as u32)
        };
        match (word & TAG, word) {
            (0, 0) => Slot::Empty,
            (0, PENDING) => Slot::Pending,
            (GIVEN, _) => Slot::Given(seq()),
            (HOLDING, _) => Slot::Holding(seq()),
            _ => Slot::Expired,
        }
    }
}

/// The writer's look at every reader's slots, every other process's a block at a time from the first until there
/// is none, and this process's `own` blocks, a slot at a time, once in a transaction and under the writer lock. A slot it finds pending
/// it gives `newest`; one holding a snapshot behind `newest`, or given one, whose lease of `lease` milliseconds has
/// run out by `now`, it marks expired; and it says the oldest snapshot the rest hold, or was given.
///
/// A block made while it looks is all zero, and a slot marked in it after the look is a reader that loads a
/// number no older than `newest` ([`System::slots`]). It is [`list`] and [`look_through`], asking the system for
/// every block again; a writer that keeps what it listed, while the membership word stands, asks for none.
///
/// # Errors
///
/// What the system refused. Nothing is then known of the readers, and nothing is to be reused on the look.
pub fn look<S: System>(system: &mut S, own: u32, newest: Seq, now: u64, lease: u64) -> Result<Option<Seq>, Fault> {
    let mut blocks = list(system)?;
    let me = system.me();
    for block in 0..own {
        // A block of this process's own is made by asking for it: so its own are the `own` it has made.
        blocks.extend(system.slots(me, block, WORDS)?);
    }
    Ok(look_through(&blocks, newest, now, lease))
}

/// Every other process's blocks of reader slots: the processes whose own lock files are there, and each one's
/// blocks from the first until there is none.
///
/// **The membership word.** A process makes its blocks itself, in order from the first, and they go only with its
/// own lock file, all of them: so a block not found here was made after the scan passed it. A process that makes a
/// block adds one to the lock file's membership word after making it and before marking a slot in it, and a
/// writer that keeps what this found, with the word as it loaded it before, needs to list again only once the word
/// has moved: a block made since, and not found, either was added for before the writer loaded the word, which then
/// moved, or after, and then every slot in it is marked after, by a reader that loads a number no older than the
/// writer's newest. A forgotten process's file is added for too, so that its blocks, kept, do not hold back for
/// ever what a kept slot in them held. That is `models::membership`, a block in it being a file of its own.
///
/// # Errors
///
/// What the system refused.
pub fn list<S: System>(system: &mut S) -> Result<Vec<S::Shared>, Fault> {
    let mut blocks = Vec::new();
    for process in system.others()? {
        for block in 0.. {
            let Some(slots) = system.slots(process, block, WORDS)? else { break };
            blocks.push(slots);
        }
    }
    Ok(blocks)
}

/// The look at the slots of `blocks`, as [`look`] has it, asking the system nothing.
pub fn look_through<'a, W: Shared + 'a>(
    blocks: impl IntoIterator<Item = &'a W>,
    newest: Seq,
    now: u64,
    lease: u64,
) -> Option<Seq> {
    let mut oldest = None;
    for slots in blocks {
        for at in 0..SLOTS {
            if let Some(held) = look_at(slots, at, newest, now, lease) {
                oldest = Some(held.min(oldest.unwrap_or(held)));
            }
        }
    }
    oldest
}

/// One slot looked at: what it holds once looked at, if anything.
fn look_at<W: Shared>(slots: &W, at: usize, newest: Seq, now: u64, lease: u64) -> Option<Seq> {
    let (state, began) = (2 * at, 2 * at + 1);
    let word = slots.load(state);
    match Slot::read(word, newest) {
        Slot::Empty | Slot::Expired => None,
        Slot::Pending => {
            // When it gave, unless the reader is kept: by a swap, since a slot read pending may be another's since, and
            // kept, by the time this is stored.
            let was = slots.load(began);
            if was != KEPT {
                let _ = slots.swap(began, was, now);
            }
            // Refused, the reader's own swap went first: it holds what it loaded, which is no older than `newest`,
            // or it has ended. Either way it holds nothing older.
            slots.swap(state, word, Slot::Given(newest).word()).ok().map(|_| newest)
        }
        slot @ (Slot::Given(seq) | Slot::Holding(seq)) => {
            // A given slot's lease is from when it was given, whatever it was given; a holder's is from when it
            // took its snapshot, and only one behind the newest is marked.
            let began = slots.load(began);
            let gone = began != KEPT && now.saturating_sub(began) >= lease;
            let markable = matches!(slot, Slot::Given(_)) || seq < newest;
            match gone && markable && slots.swap(state, word, Slot::Expired.word()).is_ok() {
                true => None,
                false => Some(seq),
            }
        }
    }
}

/// A reader's start in a slot of its own, `committed` the lock file's committed number: mark, load, swap, and take
/// what a writer gave it. Say the number it holds. Its lease begins `now`, or never if `now` is [`KEPT`].
///
/// # Errors
///
/// None as such: a slot a writer marked expired before the reader took what it was given is begun again, and that
/// is said by [`Started::Again`].
pub fn start<W: Shared>(slots: &W, at: usize, now: u64, committed: impl Fn() -> Seq) -> Started {
    let (state, began) = (2 * at, 2 * at + 1);
    slots.store(began, now);
    slots.store(state, Slot::Pending.word());
    let loaded = committed();
    match slots.swap(state, Slot::Pending.word(), Slot::Holding(loaded).word()) {
        Ok(_) => Started::Holding(loaded),
        // What it was given is no newer than the committed number now, and may be newer than what it loaded.
        Err(word) => match Slot::read(word, committed()) {
            Slot::Given(given) => {
                slots.store(began, now);
                match slots.swap(state, word, Slot::Holding(given).word()) {
                    Ok(_) => Started::Holding(given),
                    Err(_) => Started::Again,
                }
            }
            _ => Started::Again,
        },
    }
}

/// How a reader's start went.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Started {
    /// Its slot holds this snapshot.
    Holding(Seq),
    /// A writer marked its slot expired before it took what it was given: it begins again.
    Again,
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::{Cell, RefCell};

    /// A step another process takes on the two words.
    type Step<'a> = &'a dyn Fn(&[Cell<u64>; 2]);

    /// Two words, and a step another process takes right after one of them is loaded: once.
    struct Racing<'a> {
        words: [Cell<u64>; 2],
        after: RefCell<Option<(usize, Step<'a>)>>,
    }

    impl Racing<'_> {
        fn new(state: Slot, began: u64) -> Self {
            Racing { words: [Cell::new(state.word()), Cell::new(began)], after: RefCell::new(None) }
        }
    }

    impl Shared for Racing<'_> {
        fn words(&self) -> usize {
            2
        }

        fn load(&self, word: usize) -> u64 {
            let was = self.words[word].get();
            let step = self.after.borrow_mut().take_if(|(after, _)| *after == word);
            if let Some((_, step)) = step {
                step(&self.words);
            }
            was
        }

        fn store(&self, word: usize, value: u64) {
            self.words[word].set(value);
        }

        fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
            let was = self.words[word].get();
            if was == current {
                self.words[word].set(new);
                Ok(was)
            } else {
                Err(was)
            }
        }

        fn add(&self, word: usize, more: u64) -> u64 {
            let was = self.words[word].get();
            self.words[word].set(was.wrapping_add(more));
            was
        }
    }

    /// A kept reader whose swap to holding goes right after a writer reads its slot pending keeps its mark: the
    /// writer's look stores no time over it, and no later look marks it expired.
    #[test]
    fn a_kept_reader_that_takes_its_slot_as_a_writer_looks_is_kept() {
        let (loaded, newest) = (Seq::new(1, 3), Seq::new(1, 9));
        let slots = Racing::new(Slot::Pending, KEPT);
        let holds = |words: &[Cell<u64>; 2]| words[0].set(Slot::Holding(loaded).word());
        *slots.after.borrow_mut() = Some((0, &holds));
        assert_eq!(look_at(&slots, 0, newest, 100, 1_000), None, "the reader's swap went first");
        assert_eq!(Slot::read(slots.load(0), newest), Slot::Holding(loaded));
        assert_eq!(slots.load(1), KEPT);
        assert_eq!(look_at(&slots, 0, newest, 1_000_000, 1_000), Some(loaded), "a kept reader is never expired");
    }

    /// A slot read pending of an ordinary reader, which then holds, ends, and is taken by a kept reader before the
    /// writer stores when it gave: the time read is gone, and the kept mark stays.
    #[test]
    fn a_slot_taken_by_a_kept_reader_after_a_writer_reads_it_pending_is_kept() {
        let (loaded, newest) = (Seq::new(1, 3), Seq::new(1, 9));
        let slots = Racing::new(Slot::Pending, 40);
        let kept = |words: &[Cell<u64>; 2]| {
            words[1].set(KEPT);
            words[0].set(Slot::Holding(loaded).word());
        };
        *slots.after.borrow_mut() = Some((1, &kept));
        assert_eq!(look_at(&slots, 0, newest, 100, 1_000), None);
        assert_eq!(slots.load(1), KEPT);
        assert_eq!(look_at(&slots, 0, newest, 1_000_000, 1_000), Some(loaded), "a kept reader is never expired");
    }

    /// A writer that gives an ordinary pending slot stores when it gave, and the lease runs from then.
    #[test]
    fn a_writer_that_gives_a_pending_slot_stores_when_it_gave() {
        let newest = Seq::new(1, 9);
        let slots = Racing::new(Slot::Pending, 40);
        assert_eq!(look_at(&slots, 0, newest, 100, 1_000), Some(newest));
        assert_eq!(slots.load(1), 100);
        assert_eq!(look_at(&slots, 0, newest, 1_099, 1_000), Some(newest));
        assert_eq!(look_at(&slots, 0, newest, 1_100, 1_000), None, "its lease ran out");
    }

    /// Every state is the word it was, and a held number's epoch is the newest with its low bits that is not past
    /// the newest commit's.
    #[test]
    fn a_slot_is_read_as_it_was_written() {
        let newest = Seq::new(5, 9);
        for slot in
            [Slot::Empty, Slot::Pending, Slot::Expired, Slot::Given(Seq::new(5, 7)), Slot::Holding(Seq::new(4, 1))]
        {
            assert_eq!(Slot::read(slot.word(), newest), slot);
        }
        assert_eq!(Slot::Empty.word(), 0, "a block made all zero is all empty slots");
        // The epoch past 2^30 is told by the newest commit's.
        let far = Seq::new((1 << 30) + 3, 2);
        assert_eq!(
            Slot::read(Slot::Holding(Seq::new((1 << 30) + 2, 8)).word(), far),
            Slot::Holding(Seq::new((1 << 30) + 2, 8))
        );
        assert_eq!(
            Slot::read(Slot::Holding(Seq::new((1 << 30) - 1, 8)).word(), far),
            Slot::Holding(Seq::new((1 << 30) - 1, 8))
        );
        // One whose low bits are past the newest's, below 2^30, is of no reader there can be: the oldest.
        assert_eq!(Slot::read(Slot::Holding(Seq::new(7, 1)).word(), newest), Slot::Holding(Seq::new(0, 1)));
        // A word that is no state is expired.
        assert_eq!(Slot::read(3, newest), Slot::Expired);
        assert_eq!(Slot::read(0b01 << 62, newest), Slot::Expired);
    }
}
