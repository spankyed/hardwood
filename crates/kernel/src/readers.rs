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
//! newest being one that may be expired at any time or never. It is kept only once its reader has taken a snapshot:
//! a writer that gives a pending slot stores when it gave, and that lease runs as any other until the reader takes
//! what it was given, storing [`KEPT`] first.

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
/// number no older than `newest` ([`System::slots`]).
///
/// # Errors
///
/// What the system refused. Nothing is then known of the readers, and nothing is to be reused on the look.
pub fn look<S: System>(system: &mut S, own: u32, newest: Seq, now: u64, lease: u64) -> Result<Option<Seq>, Fault> {
    let mut oldest = None;
    let me = system.me();
    let mut processes: Vec<u64> = system.others()?;
    processes.push(me);
    for process in processes {
        for block in 0.. {
            // A block of this process's own is made by asking for it: so its own are the `own` it has made.
            if process == me && block >= own {
                break;
            }
            let Some(slots) = system.slots(process, block, WORDS)? else { break };
            for at in 0..SLOTS {
                if let Some(held) = look_at(&slots, at, newest, now, lease) {
                    oldest = Some(held.min(oldest.unwrap_or(held)));
                }
            }
        }
    }
    Ok(oldest)
}

/// One slot looked at: what it holds once looked at, if anything.
fn look_at<W: Shared>(slots: &W, at: usize, newest: Seq, now: u64, lease: u64) -> Option<Seq> {
    let (state, began) = (2 * at, 2 * at + 1);
    let word = slots.load(state);
    match Slot::read(word, newest) {
        Slot::Empty | Slot::Expired => None,
        Slot::Pending => {
            slots.store(began, now);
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
