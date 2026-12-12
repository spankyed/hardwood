//! The journal over a system: records appended at a tail, in numbered segments, and read back in order.
//!
//! `docs/design.md` (Commit, durability and recovery, "The journal's files") says what the journal is; this is
//! that, and nothing about what records mean. What a commit, a checkpoint or a recovery does with the journal is
//! theirs. The bytes of a segment's header and of a record are `format::journal`'s.
//!
//! - **It is written only at its tail.** [`Journal::append`] writes a record where the tail is and moves the
//!   tail past it. Whatever was past the tail is dead, and is written over, never stepped past. A record carries
//!   the chain hash of the one before it, so nothing dead is read as part of the history: a reader takes a record
//!   only if it follows the one before.
//! - **The chain leaves a segment by a seal.** A record that would leave a segment too little room for a seal
//!   goes into the next segment, and a seal naming that one is appended before it. A record never spans
//!   segments.
//! - **A segment is used only once it is made, its header is written and synced, and its creation is synced into
//!   the directory.** Segments are made one at a time: [`Journal::ready`] makes the one after the tail's, and
//!   the journal makes it itself if it moves into one that is not ready.
//! - **Reading starts at the head of the run of consecutive segments that ends at the highest.** A segment that
//!   is back the other side of a gap is no part of the journal. The highest segment may be one whose making a
//!   crash cut short, with no header or part of one: nothing was ever written into it, and it is not read. Any
//!   other segment of the run whose header is not whole is damage, and is refused.
//! - **The first record read is taken on its own checksum,** and every one after it must follow the one before.
//!   Reading stops at the first that is not whole or does not follow, and that is where the tail is.
//!
//! A [`Reading`] is how the journal is read: from the head of the run when it is opened, and from the tail when a
//! writer finds that one before it died while appending.
//!
//! **Past the tail is zeros wherever no write is cut short** (`docs/design.md`, The journal's files): so an open
//! that finds anything else within a record's most past where reading stopped found a write cut short
//! ([`Journal::cut_past`]). Each place the tail goes back zeros what lies past it ([`Journal::zero_past`],
//! [`Journal::give_up`]), by punching a hole or by writing zeros where the system refuses one, and none of it is
//! synced when it is written: it reaches the medium with the next sync of its segment, or by
//! [`Journal::sync_zeros`] as the process closes. A system that refuses both leaves what is there, which the next
//! open may take for a write cut short.
//!
//! **What [`Journal::sync`] says is of this process's descriptors.** A segment's descriptor is opened the first
//! time this process touches it, and a failed write-back is told only to descriptors that were open when it
//! happened (`System`'s contract, held by #89 on the simulated machine). So a sync through a descriptor opened
//! after another process appended a record says nothing of that record. Whose sync acknowledges a commit durable
//! is the commit's to decide, by when each descriptor was opened; a sync returning here is not that alone.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use hardwood_format::Malformed;
use hardwood_format::file::Database;
use hardwood_format::hash::Hash128;
use hardwood_format::journal::{Kind, Op, Record, Refused, Segment, Writer, chain};
use hardwood_format::seq::Seq;

use crate::system::{Fault, File, System};

/// Where a record begins: a segment, and how many bytes into it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Place {
    /// The segment's number.
    pub segment: u64,
    /// How many bytes into it.
    pub at: u64,
}

impl Place {
    /// The head of a segment: where its first record begins.
    #[must_use]
    pub const fn head(segment: u64) -> Place {
        Place { segment, at: Segment::BYTES as u64 }
    }
}

/// How many bytes a seal is.
pub const SEAL: u64 = 48;

/// How far past where reading stopped an open looks for what a write cut short left there: a record's most, which
/// is as far as a record that was being written when it was cut can reach.
pub const LOOKED_PAST: u64 = Record::MOST as u64;

/// The block a hole is punched in: what is zeroed of a part of one is written with zeros, since a system may punch
/// only whole blocks.
const BLOCK: u64 = 4096;

/// Zeros, to write a few at a time.
static ZEROS: [u8; 1 << 16] = [0; 1 << 16];

/// Write zeros over the `len` bytes at `at`.
fn write_zeros<F: File>(file: &mut F, mut at: u64, len: u64) -> Result<(), Fault> {
    let end = at + len;
    while at < end {
        let next = (end - at).min(ZEROS.len() as u64);
        file.write(at, &ZEROS[..usize::try_from(next).expect("at most the zeros there are")])?;
        at += next;
    }
    Ok(())
}

/// Make the `len` bytes at `at` zeros: the whole blocks among them punched, or written with zeros if the system
/// refuses, and the parts of a block at either end written with zeros.
fn zero<F: File>(file: &mut F, at: u64, len: u64) -> Result<(), Fault> {
    let end = at + len;
    let first = at.next_multiple_of(BLOCK).min(end);
    let last = (end / BLOCK * BLOCK).max(first);
    write_zeros(file, at, first - at)?;
    if last > first && file.punch(first, last - first).is_err() {
        write_zeros(file, first, last - first)?;
    }
    write_zeros(file, last, end - last)
}

/// How many times the segments are listed to find the journal. Each after the first is for a process that stalled
/// between listing them and opening them while another made as many more and took checkpoints of them.
pub const LISTINGS: usize = 8;

/// The fewest bytes a segment is: a header, the largest record, and the seal after it.
pub const LEAST: u64 = Segment::BYTES as u64 + Record::MOST as u64 + SEAL;

/// The bytes the door makes a segment (W22): sixteen times [`LEAST`] and a little less, so that a segment is made,
/// with its sync and its directory's, once in some 15 MiB of journal at the least, where at [`LEAST`] it was once in
/// 1 MiB. A database's segments may be of any length from [`LEAST`] up: each process makes those it makes at the
/// size it is given, and fills each to the end another made it.
pub const SEGMENT: u64 = 16 << 20;

/// Why the journal could not do what it was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The system refused.
    System(Fault),
    /// There is no segment whose header is whole: the journal was never made, or its making was cut short.
    NoJournal,
    /// A segment of the run has a header that is not one, and it is not the highest, its making cut short: one whose
    /// header is whole and of another version, or that has a record, was made.
    Segment {
        /// Its number.
        number: u64,
        /// Why.
        why: Malformed,
    },
    /// A segment's header says another number than the one it is named by.
    Misnumbered {
        /// The number it is named by.
        number: u64,
        /// The number its header says.
        says: u64,
    },
    /// A segment has a record, and the data file is as one not yet made: what is there is not to be made over.
    Used(u64),
    /// A segment is of another database.
    OtherDatabase {
        /// Its number.
        number: u64,
        /// The database it says it is of.
        database: Database,
    },
    /// A seal, whole and following the record before it, names a segment that is not the next.
    Seal {
        /// The segment it is in.
        number: u64,
        /// The segment it names.
        next: u64,
    },
    /// A segment the journal is to read or write is not there.
    Missing(u64),
    /// The record is more than a record may be.
    TooLarge,
    /// A seal was asked to be appended: the journal appends its own.
    NotASeal,
    /// The records to be appended again cannot be read whole and in order beyond this place.
    Unreadable {
        /// Where reading stopped.
        at: Place,
    },
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Error {
        Error::System(fault)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Error::System(fault) => write!(f, "{fault}"),
            Error::NoJournal => write!(f, "there is no journal segment whose header is whole"),
            Error::Segment { number, why } => write!(f, "journal segment {number}: {why}"),
            Error::Used(number) => {
                write!(f, "journal segment {number} has a record, and the data file has no header")
            }
            Error::Misnumbered { number, says } => write!(f, "journal segment {number} says it is {says}"),
            Error::OtherDatabase { number, .. } => write!(f, "journal segment {number} is of another database"),
            Error::Seal { number, next } => write!(f, "a seal in journal segment {number} names segment {next}"),
            Error::Missing(number) => write!(f, "journal segment {number} is not there"),
            Error::TooLarge => write!(f, "a record is larger than a record may be"),
            Error::NotASeal => write!(f, "the journal appends its own seals"),
            Error::Unreadable { at } => write!(f, "the journal cannot be read past {at:?} to be appended again"),
        }
    }
}

impl core::error::Error for Error {}

/// One process's hold on the journal: a descriptor of each segment it has used, where the tail is, and the
/// chain hash of the record before it.
pub struct Journal<F: File> {
    database: Database,
    /// How many bytes a segment it makes is.
    size: u64,
    /// Every segment it knows to be whole from its header, with this process's descriptor of it once it has one.
    segments: BTreeMap<u64, Option<F>>,
    tail: Place,
    /// The chain hash of the record before the tail, if any is known.
    chain: Option<Hash128>,
    /// The segment this process last made ready. Made ready, a segment stays so: it is deleted only once the
    /// tail is past it, and the tail never goes back into a segment it has left but by a reading of it.
    ready: Option<u64>,
    /// For each segment, a length it has at least: what this process made it, or last asked of it (W10). Nothing
    /// cuts a segment: it is made, or made again, as long as it was or as the maker's size, whichever is longer, and
    /// a write within it does not move its end. So what one process learned of a segment's length holds for it from
    /// then on, as a floor; another process with a longer size may have made it longer since.
    least: BTreeMap<u64, u64>,
    /// Each segment written since it was last synced.
    unsynced: BTreeSet<u64>,
    /// For each segment this process has a descriptor of, the newest commit whose record may have been written
    /// before it opened it: what a failed write-back of may not be told to it. It vouches for later ones.
    opened_after: BTreeMap<u64, Seq>,
    /// What a descriptor opened now is opened after, as the process last learned it.
    opening: Seq,
    /// How many stretches this process has appended again.
    appended_again: u64,
    /// The furthest this process has written, a record or a part of one: as far as a writer that gives up zeros.
    furthest: Place,
    /// Each segment this process zeroed and has not synced since.
    zeroed: BTreeSet<u64>,
    /// Where a record is put together before it is written.
    buffer: Vec<u8>,
    /// How many bytes its readings have copied out of its segments.
    copied: u64,
}

/// Opened after every commit there could be: a descriptor that vouches for nothing.
const NOTHING: Seq = Seq::from_bytes([0xFF; 8]);

impl<F: File> fmt::Debug for Journal<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Journal")
            .field("segments", &self.segments.keys().collect::<Vec<_>>())
            .field("tail", &self.tail)
            .field("ready", &self.ready)
            .field("unsynced", &self.unsynced)
            .finish_non_exhaustive()
    }
}

/// Make a segment, or make again one whose making may have been cut short: as long as `size`, its header
/// written and synced, and its creation synced into the directory. What it holds past its header is dead. Its
/// length is what it is made: never shorter than it was, a making cut short by a process whose segments are longer
/// included.
///
/// The length asked is handed to the grow ([`File::grow_from`]), which holds only where nobody can make the segment
/// longer between the ask and the grow: a segment is made under the writer lock (by [`Journal::ready`], from
/// [`Journal::append`]), or as the first of a database nobody else has yet ([`Journal::make`]). A making outside the
/// lock, ahead of need, would have to ask again: a maker of shorter segments, its ask gone stale, would set a segment
/// another had just made longer back to its own size.
fn make<S: System>(system: &mut S, database: Database, number: u64, size: u64) -> Result<(S::File, u64), Error> {
    let mut file = system.segment(number, true)?.ok_or(Error::Missing(number))?;
    let was = file.len();
    let len = was.max(size);
    file.grow_from(was, len)?;
    file.write(0, &Segment { database, number }.to_bytes())?;
    file.sync()?;
    system.sync_directory()?;
    Ok((file, len))
}

/// Whether a segment has a record, whole or not: its header was whole once, since nothing is written into one whose making
/// was cut short, and what is past the header of one that was made and not written into is zeros.
fn has_a_record<F: File>(file: &F) -> Result<bool, Fault> {
    let mut first = [0; 4];
    match file.copy_out(Place::head(0).at, &mut first) {
        Ok(()) => Ok(first != [0; 4]),
        Err(Fault::PastTheEnd { .. }) => Ok(false),
        Err(fault) => Err(fault),
    }
}

/// What a segment's header says, or why it is not one.
fn header<F: File>(file: &F) -> Result<Segment, Result<Malformed, Fault>> {
    let mut bytes = [0; Segment::BYTES];
    match file.copy_out(0, &mut bytes) {
        Ok(()) => Segment::from_bytes(&bytes).map_err(Ok),
        Err(Fault::PastTheEnd { .. }) => {
            let has = usize::try_from(file.len()).unwrap_or(usize::MAX);
            Err(Ok(Malformed::TooShort { needs: Segment::BYTES, has }))
        }
        Err(fault) => Err(Err(fault)),
    }
}

impl<F: File> Journal<F> {
    /// Make the journal of a new database: its first segment, numbered zero, ready, with nothing in it.
    ///
    /// # Panics
    ///
    /// If `size` is less than [`LEAST`].
    ///
    /// # Errors
    ///
    /// What the system refused.
    pub fn make<S: System<File = F>>(system: &mut S, database: Database, size: u64) -> Result<Journal<F>, Error> {
        assert!(size >= LEAST, "a segment of {size} bytes has no room for the largest record and a seal");
        let (file, len) = make(system, database, 0, size)?;
        let mut journal = Journal::new(database, size);
        journal.segments.insert(0, Some(file));
        journal.least.insert(0, len);
        // Made by this process, before any record was written into it.
        journal.opened_after.insert(0, Seq::NONE);
        Ok(journal)
    }

    /// The journal as it is found: the newest run of segments, its tail at the head of the first, before any
    /// record has been read. [`Journal::read`] reads it from there, and where that reading ends is the tail. It is
    /// found without a lock, so another process's trim may delete segments of the run before they are opened: the
    /// run then begins after the last one gone. A process that stalls may find every one of them gone, the newest it
    /// listed included, and lists them again.
    ///
    /// # Panics
    ///
    /// If `size` is less than [`LEAST`].
    ///
    /// # Errors
    ///
    /// [`Error::NoJournal`] if no segment has a whole header, [`Error::Segment`] for one of the run whose header is
    /// not whole and whose making was not cut short, [`Error::Misnumbered`] and [`Error::OtherDatabase`] for one whose
    /// header says what it should not, [`Error::Missing`] if every segment listed is gone when it is
    /// opened, as many times as it is listed ([`LISTINGS`]), and what the system refused.
    pub fn open<S: System<File = F>>(system: &mut S, database: Database, size: u64) -> Result<Journal<F>, Error> {
        assert!(size >= LEAST, "a segment of {size} bytes has no room for the largest record and a seal");
        let mut missing = None;
        for _ in 0..LISTINGS {
            match Self::listed(system, database, size)? {
                Ok(journal) => return Ok(journal),
                Err(gone) => missing = Some(gone),
            }
        }
        Err(Error::Missing(missing.expect("it was listed")))
    }

    /// The journal of one listing of the segments, or the newest segment listed where it was found with nothing of
    /// its run left to open.
    fn listed<S: System<File = F>>(
        system: &mut S,
        database: Database,
        size: u64,
    ) -> Result<Result<Journal<F>, u64>, Error> {
        let numbers = system.segments()?;
        let Some(&highest) = numbers.last() else { return Err(Error::NoJournal) };
        let first = numbers.iter().rev().zip(0..).take_while(|(number, back)| **number + back == highest).count();
        let run = &numbers[numbers.len() - first..];
        let mut journal = Journal::new(database, size);
        let mut gone = false;
        for &number in run {
            // Found and then gone: a trim of another process's, which deletes every segment below a point, so every
            // one opened before it was trimmed too, and the journal begins after it.
            let Some(file) = system.segment(number, false)? else {
                gone = true;
                journal.segments.clear();
                journal.opened_after.clear();
                continue;
            };
            // A segment whose header is not whole is one being made, or one whose making was cut short, only where
            // it is the highest and nothing is written into it. Whether something is, is asked before the header is
            // read again: a making writes its header before any record, so another process's making seen between
            // the two reads shows its header to the second, and a record past no header is damage.
            let read = match header(&file) {
                Err(Ok(why))
                    if number == highest && !matches!(why, Malformed::UnknownVersion(_) | Malformed::Reserved) =>
                {
                    let recorded = has_a_record(&file)?;
                    match header(&file) {
                        Err(Ok(_)) if !recorded => continue,
                        again => again,
                    }
                }
                read => read,
            };
            match read {
                Ok(segment) if segment.number != number => {
                    return Err(Error::Misnumbered { number, says: segment.number });
                }
                Ok(segment) if segment.database != database => {
                    return Err(Error::OtherDatabase { number, database: segment.database });
                }
                Ok(_) => {
                    journal.segments.insert(number, Some(file));
                    journal.opened_after.insert(number, NOTHING);
                }
                Err(Ok(why)) => return Err(Error::Segment { number, why }),
                Err(Err(fault)) => return Err(Error::System(fault)),
            }
        }
        let Some(&first) = journal.segments.keys().next() else {
            // The newest there is is never trimmed, and the newest of a listing is once others are made after it.
            return if gone { Ok(Err(highest)) } else { Err(Error::NoJournal) };
        };
        journal.tail = Place::head(first);
        Ok(Ok(journal))
    }

    /// A segment that has a record, of whatever database and version, if one does.
    ///
    /// # Errors
    ///
    /// What the system refused.
    pub fn used<S: System<File = F>>(system: &mut S) -> Result<Option<u64>, Error> {
        for number in system.segments()? {
            if let Some(file) = system.segment(number, false)?
                && has_a_record(&file)?
            {
                return Ok(Some(number));
            }
        }
        Ok(None)
    }

    fn new(database: Database, size: u64) -> Journal<F> {
        Journal {
            database,
            size,
            segments: BTreeMap::new(),
            tail: Place::head(0),
            chain: None,
            ready: None,
            least: BTreeMap::new(),
            unsynced: BTreeSet::new(),
            opened_after: BTreeMap::new(),
            opening: NOTHING,
            appended_again: 0,
            furthest: Place::head(0),
            zeroed: BTreeSet::new(),
            buffer: vec![0; Record::MOST],
            copied: 0,
        }
    }

    /// Which database it is of.
    #[must_use]
    pub fn database(&self) -> Database {
        self.database
    }

    /// How large a segment is made.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// How long segment `number` is, to count its bytes by: the length this process knows it to have at least, as it
    /// made it or asked it for room ([`Journal::append`]); where it knows none, its tail's, or the size it makes them
    /// where it knows that none either. A database's segments are of the size the process that made each was given,
    /// so where processes given different sizes wrote they differ, whatever size the process that counts makes.
    fn counted(&self, number: u64) -> u64 {
        let known = |number| self.least.get(&number).copied();
        known(number).or_else(|| known(self.tail.segment)).unwrap_or(self.size)
    }

    /// The bytes of journal from `from` to `to`, each segment between counted at the length this process knows it
    /// to have, or its tail's where it knows none (W22): what a checkpoint is due for.
    #[must_use]
    pub fn between(&self, from: Place, to: Place) -> u64 {
        let segments: u64 = (from.segment..to.segment).map(|number| self.counted(number)).sum();
        (segments + to.at).saturating_sub(from.at)
    }

    /// The oldest segment of those wholly behind its tail's that `bytes` of them reach back to, each counted as
    /// [`Journal::between`] counts it (W22): what the feed's cap keeps.
    #[must_use]
    pub fn back(&self, bytes: u64) -> u64 {
        let (mut segment, mut held) = (self.tail.segment, 0);
        while segment > 0 && held + self.counted(segment - 1) <= bytes {
            held += self.counted(segment - 1);
            segment -= 1;
        }
        segment
    }

    /// Where the next record goes.
    #[must_use]
    pub fn tail(&self) -> Place {
        self.tail
    }

    /// The chain hash of the record before the tail, if one is known: none before the first record of the
    /// journal, and none at the head of a run before it has been read.
    #[must_use]
    pub fn chain(&self) -> Option<Hash128> {
        self.chain
    }

    /// How many bytes its readings have copied out of its segments.
    #[must_use]
    pub fn copied(&self) -> u64 {
        self.copied
    }

    /// Whether this process has a descriptor of a segment: one it read, made or opened. A segment a seal names that it
    /// has none of and that is not there was deleted, since a seal names one made ready before it is appended.
    #[must_use]
    pub fn holds(&self, number: u64) -> bool {
        matches!(self.segments.get(&number), Some(Some(_)))
    }

    /// Put the tail where it is: where a reading ended, or where another process left it.
    pub fn at(&mut self, tail: Place, chain: Option<Hash128>) {
        self.tail = tail;
        self.chain = chain;
    }

    /// Read from the tail, following the chain from the record before it, or taking the first record on its own
    /// checksum if no chain is known.
    pub fn read(&mut self) -> Reading<'_, F> {
        let (at, follows) = (self.tail, self.chain);
        Reading { journal: self, at, follows, done: false }
    }

    /// This process's descriptor of a segment, opened if it has none.
    fn file<S: System<File = F>>(&mut self, system: &mut S, number: u64) -> Result<&mut F, Error> {
        if !matches!(self.segments.get(&number), Some(Some(_))) {
            let file = system.segment(number, false)?.ok_or(Error::Missing(number))?;
            self.segments.insert(number, Some(file));
            self.opened_after.insert(number, self.opening);
        }
        Ok(self.segments.get_mut(&number).and_then(Option::as_mut).expect("it was just opened"))
    }

    /// Make the segment after the tail's ready to be moved into, if this process has not.
    ///
    /// # Errors
    ///
    /// What the system refused. Nothing is then ready, and it is made again when it is next asked for.
    pub fn ready<S: System<File = F>>(&mut self, system: &mut S) -> Result<(), Error> {
        let next = self.tail.segment + 1;
        if self.ready != Some(next) {
            let (file, len) = make(system, self.database, next, self.size)?;
            self.segments.insert(next, Some(file));
            self.least.insert(next, len);
            // Made by this process, before any record was written into it.
            self.opened_after.insert(next, Seq::NONE);
            self.ready = Some(next);
        }
        Ok(())
    }

    /// Append a record at the tail, and say where it begins. A record that would leave its segment no room for
    /// a seal goes into the next segment, made ready if it is not, after a seal naming it.
    ///
    /// # Errors
    ///
    /// [`Error::NotASeal`] for a seal, [`Error::TooLarge`] for more operations than a record holds, and what the
    /// system refused. A write the system refused leaves the tail where it was, with what was written past it
    /// dead.
    pub fn append<S: System<File = F>>(
        &mut self,
        system: &mut S,
        kind: Kind,
        epoch: u32,
        durable: Seq,
        ops: &[Op<'_>],
    ) -> Result<Place, Error> {
        if matches!(kind, Kind::Seal { .. }) {
            return Err(Error::NotASeal);
        }
        let len = self.build(kind, epoch, durable, ops)?;
        if !self.has_room(system, self.tail.segment, self.tail.at + len + SEAL)? {
            let next = self.tail.segment + 1;
            if self.ready != Some(next) {
                self.ready(system)?;
            }
            let seal = self.build(Kind::Seal { next }, epoch, durable, &[])?;
            let (_, chain) = self.write(seal)?;
            self.at(Place::head(next), Some(chain));
            self.build(kind, epoch, durable, ops)?;
        }
        let place = self.tail;
        let (tail, chain) = self.write(len)?;
        self.at(tail, Some(chain));
        Ok(place)
    }

    /// Whether a segment reaches `end`: by the length this process knows it has at least, and asked only where that
    /// does not reach it, since another process may have made it longer (W10). Asked every time, which is the
    /// definition, in a build with checks, where the length known is held to be no more than the length asked.
    fn has_room<S: System<File = F>>(&mut self, system: &mut S, number: u64, end: u64) -> Result<bool, Error> {
        let known = self.least.get(&number).copied();
        let file = self.file(system, number)?;
        if cfg!(debug_assertions) {
            let asked = file.len();
            assert!(
                known.is_none_or(|known| known <= asked),
                "segment {number} is {asked} bytes, shorter than the {known:?} it was known to have"
            );
        }
        if known.is_some_and(|known| end <= known) {
            return Ok(true);
        }
        let asked = file.len();
        self.least.insert(number, asked);
        Ok(end <= asked)
    }

    /// Put a record together in the buffer, following the record before the tail, and say how long it is.
    fn build(&mut self, kind: Kind, epoch: u32, durable: Seq, ops: &[Op<'_>]) -> Result<u64, Error> {
        let follows = self.chain.unwrap_or_default();
        let mut writer = Writer::new(&mut self.buffer, kind, epoch, durable, follows).map_err(|_| Error::TooLarge)?;
        for op in ops {
            writer.push(op).map_err(|refused| match refused {
                Refused::Full => Error::TooLarge,
                Refused::NoOps => Error::NotASeal,
            })?;
        }
        Ok(writer.finish() as u64)
    }

    /// Write the record in the buffer at the tail: where the tail is after it, and its chain hash.
    fn write(&mut self, len: u64) -> Result<(Place, Hash128), Error> {
        let Place { segment, at } = self.tail;
        let record = &self.buffer[..usize::try_from(len).expect("a record is at most a MiB")];
        let chain = chain(record);
        let file = self.segments.get_mut(&segment).and_then(Option::as_mut).ok_or(Error::Missing(segment))?;
        self.unsynced.insert(segment);
        // Counted before it is written: a write the system refuses may have written some of it.
        self.furthest = self.furthest.max(Place { segment, at: at + len });
        file.write(at, record)?;
        Ok((Place { segment, at: at + len }, chain))
    }

    /// Put on the medium everything this process has appended, oldest segment first.
    ///
    /// # Errors
    ///
    /// What the system refused: what is on the medium is then unknown, as `docs/design.md` says of a sync that
    /// fails.
    pub fn sync(&mut self) -> Result<(), Error> {
        while let Some(&number) = self.unsynced.first() {
            let file = self.segments.get_mut(&number).and_then(Option::as_mut).ok_or(Error::Missing(number))?;
            file.sync()?;
            self.unsynced.remove(&number);
            self.zeroed.remove(&number);
        }
        Ok(())
    }

    /// Whether anything but zeros lies within [`LOOKED_PAST`] bytes past `at`, in its segment: what a write cut
    /// short left there, where `at` is where reading stopped.
    ///
    /// # Errors
    ///
    /// What the system refused.
    pub fn cut_past<S: System<File = F>>(&mut self, system: &mut S, at: Place) -> Result<bool, Error> {
        let file = match self.file(system, at.segment) {
            Ok(file) => file,
            Err(Error::Missing(_)) => return Ok(false),
            Err(refused) => return Err(refused),
        };
        let end = file.len().min(at.at.saturating_add(LOOKED_PAST));
        let mut looked = at.at;
        let mut bytes = vec![0; ZEROS.len()];
        while looked < end {
            let next = usize::try_from((end - looked).min(ZEROS.len() as u64)).expect("at most the zeros there are");
            file.copy_out(looked, &mut bytes[..next])?;
            if bytes[..next].iter().any(|byte| *byte != 0) {
                return Ok(true);
            }
            looked += next as u64;
        }
        Ok(false)
    }

    /// Zero the journal past `at`, which is where the tail goes back to: the rest of its segment, and every segment
    /// after it past its header, since what was cut short may have reached past a seal. Nothing is synced.
    ///
    /// # Errors
    ///
    /// What the system refused: some of it may be zeroed.
    pub fn zero_past<S: System<File = F>>(&mut self, system: &mut S, at: Place) -> Result<(), Error> {
        let later: Vec<u64> = system.segments()?.into_iter().filter(|number| *number > at.segment).collect();
        let places = core::iter::once(at).chain(later.into_iter().map(Place::head));
        for Place { segment, at } in places {
            let len = match self.file(system, segment) {
                Ok(file) => file.len(),
                // Trimmed by another process, or never made: there is nothing there to zero.
                Err(Error::Missing(_)) => continue,
                Err(refused) => return Err(refused),
            };
            if at < len {
                self.zeroed.insert(segment);
                zero(self.file(system, segment)?, at, len - at)?;
            }
        }
        Ok(())
    }

    /// Give up what this process appended from `from` on, which is where its transaction began: zero it, to the
    /// furthest byte it wrote, and put the tail back there, after the record `chain` is of.
    ///
    /// # Errors
    ///
    /// What the system refused: the tail is back at `from` all the same, and some of it may be zeroed.
    pub fn give_up<S: System<File = F>>(
        &mut self,
        system: &mut S,
        from: Place,
        chain: Option<Hash128>,
    ) -> Result<(), Error> {
        self.at(from, chain);
        let furthest = core::mem::replace(&mut self.furthest, from);
        for segment in from.segment..=furthest.segment {
            let begins = if segment == from.segment { from.at } else { Place::head(segment).at };
            let len = match self.file(system, segment) {
                Ok(file) => file.len(),
                Err(Error::Missing(_)) => continue,
                Err(refused) => return Err(refused),
            };
            let ends = if segment == furthest.segment { furthest.at.min(len) } else { len };
            if begins < ends {
                self.zeroed.insert(segment);
                zero(self.file(system, segment)?, begins, ends - begins)?;
            }
        }
        Ok(())
    }

    /// Whether this process zeroed what it has not synced since: what [`Journal::sync_zeros`] syncs.
    #[must_use]
    pub fn has_zeros_unsynced(&self) -> bool {
        !self.zeroed.is_empty()
    }

    /// Put on the medium what this process zeroed and has not synced since: as it closes, so that a clean close
    /// leaves zeros past the tail whatever comes after it.
    ///
    /// # Errors
    ///
    /// What the system refused: what is on the medium is then unknown.
    pub fn sync_zeros(&mut self) -> Result<(), Error> {
        while let Some(&number) = self.zeroed.first() {
            if let Some(file) = self.segments.get_mut(&number).and_then(Option::as_mut) {
                file.sync()?;
            }
            self.unsynced.remove(&number);
            self.zeroed.remove(&number);
        }
        Ok(())
    }

    /// Say what this process knows of the commits made before now: no record in the history written before now is
    /// of a commit after `after`. A descriptor opened from now is opened after it, and so is every one opened
    /// before, since a record of a later commit is written after now. Under the writer lock with nothing in
    /// progress, `after` is the commit the copy in use names; outside it, one more, since a writer may be
    /// appending.
    pub fn since(&mut self, after: Seq) {
        self.opening = after;
        for mark in self.opened_after.values_mut() {
            *mark = (*mark).min(after);
        }
    }

    /// Whether this process vouches for every record of a commit after `durable` in the segments from `from` to
    /// `to`: its descriptor of each was opened before any of them was written. One it has no descriptor of it
    /// would open now, after them.
    #[must_use]
    pub fn vouches(&self, from: u64, to: u64, durable: Seq) -> bool {
        (from..=to).all(|number| self.opened_after.get(&number).is_some_and(|after| *after <= durable))
    }

    /// Append again, through this process's own descriptors, every record from `from` up to `to`: each is written
    /// again where it is, as it was. A record written so is one this process's sync is told of, so it vouches for
    /// it from then on, and for every record of a commit after `durable` in those segments.
    ///
    /// # Errors
    ///
    /// [`Error::Unreadable`] if the records cannot be read whole and in order as far as `to`: what was there is
    /// not there to write again. What the system refused.
    pub fn append_again<S: System<File = F>>(
        &mut self,
        system: &mut S,
        from: Place,
        to: Place,
        durable: Seq,
    ) -> Result<(), Error> {
        let (tail, chain) = (self.tail, self.chain);
        self.at(from, None);
        let mut found = Vec::new();
        let mut reading = self.read();
        let mut end = from;
        while end != to {
            let Some((place, record)) = reading.next(system)? else { break };
            found.push((place, record.bytes()));
            end = reading.end().0;
        }
        self.at(tail, chain);
        if end != to {
            return Err(Error::Unreadable { at: end });
        }
        let mut bytes = vec![0; Record::MOST];
        for (place, len) in found {
            let file = self.file(system, place.segment)?;
            file.copy_out(place.at, &mut bytes[..len])?;
            file.write(place.at, &bytes[..len])?;
            self.unsynced.insert(place.segment);
        }
        for number in from.segment..=to.segment {
            if let Some(after) = self.opened_after.get_mut(&number) {
                *after = (*after).min(durable);
            }
        }
        self.appended_again += 1;
        Ok(())
    }

    /// How many stretches this process has appended again: what it could not vouch for.
    #[must_use]
    pub fn appended_again(&self) -> u64 {
        self.appended_again
    }

    /// Put on the medium what this process's descriptors of the segments from `from` to `to` have, oldest first,
    /// opening one it has not: the segment the tail is at the head of has nothing in it yet.
    ///
    /// # Errors
    ///
    /// [`Error::Missing`] for a segment that is not there, and what the system refused: what is on the medium is
    /// then unknown.
    pub fn sync_through<S: System<File = F>>(&mut self, system: &mut S, from: u64, to: u64) -> Result<(), Error> {
        for number in from..=to {
            self.file(system, number)?.sync()?;
            self.unsynced.remove(&number);
            self.zeroed.remove(&number);
        }
        Ok(())
    }

    /// Delete every segment numbered below `below`, oldest first.
    ///
    /// # Panics
    ///
    /// If the tail is in one of them.
    ///
    /// # Errors
    ///
    /// What the system refused. The segments before the one it refused are deleted.
    pub fn trim<S: System<File = F>>(&mut self, system: &mut S, below: u64) -> Result<(), Error> {
        assert!(below <= self.tail.segment, "the tail is in segment {}, which is not to be deleted", self.tail.segment);
        let numbers = system.segments()?;
        for number in numbers.into_iter().filter(|number| *number < below) {
            self.segments.remove(&number);
            self.least.remove(&number);
            self.unsynced.remove(&number);
            self.zeroed.remove(&number);
            self.opened_after.remove(&number);
            system.delete_segment(number)?;
        }
        Ok(())
    }
}

/// The journal being read, one record at a time, from where its tail was.
pub struct Reading<'j, F: File> {
    journal: &'j mut Journal<F>,
    at: Place,
    follows: Option<Hash128>,
    done: bool,
}

impl<F: File> fmt::Debug for Reading<'_, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reading").field("at", &self.at).field("done", &self.done).finish_non_exhaustive()
    }
}

impl<F: File> Reading<'_, F> {
    /// The next record, and where it begins: nothing once a record is not whole or does not follow the one
    /// before, or there is none. After a seal it goes on at the head of the segment the seal names.
    ///
    /// # Errors
    ///
    /// [`Error::Seal`] for a seal that names a segment other than the next, and what the system refused other
    /// than a read past a segment's end, which is the end of the reading.
    pub fn next<S: System<File = F>>(&mut self, system: &mut S) -> Result<Option<(Place, Record<'_>)>, Error> {
        if self.done {
            return Ok(None);
        }
        let place = self.at;
        let Some(len) = self.whole(system)? else {
            self.done = true;
            return Ok(None);
        };
        let journal = &*self.journal;
        let record = Record::read(&journal.buffer[..len]).expect("it was read whole");
        self.follows = Some(record.chain());
        self.at = match record.kind {
            Kind::Seal { next } if next != place.segment + 1 => {
                self.done = true;
                return Err(Error::Seal { number: place.segment, next });
            }
            Kind::Seal { next } => Place::head(next),
            _ => Place { segment: place.segment, at: place.at + len as u64 },
        };
        Ok(Some((place, record)))
    }

    /// Read the record at `self.at` into the buffer, if it is whole and follows: how long it is.
    fn whole<S: System<File = F>>(&mut self, system: &mut S) -> Result<Option<usize>, Error> {
        let Place { segment, at } = self.at;
        let journal = &mut *self.journal;
        // A seal names a segment that was made ready before it was appended, by whichever process: one this process
        // has not opened was made since it opened the journal, and one that is not there was never written into, or
        // not past its head.
        match journal.file(system, segment) {
            Ok(_) => {}
            Err(Error::Missing(_)) => return Ok(None),
            Err(refused) => return Err(refused),
        }
        let file = journal.segments.get(&segment).and_then(Option::as_ref).expect("it was just opened");
        let mut head = [0; 4];
        let len = match file.copy_out(at, &mut head) {
            Ok(()) => {
                journal.copied += head.len() as u64;
                u32::from_le_bytes(head) as usize
            }
            Err(Fault::PastTheEnd { .. }) => return Ok(None),
            Err(fault) => return Err(Error::System(fault)),
        };
        if !(4..=Record::MOST).contains(&len) {
            return Ok(None);
        }
        match file.copy_out(at, &mut journal.buffer[..len]) {
            Ok(()) => journal.copied += len as u64,
            Err(Fault::PastTheEnd { .. }) => return Ok(None),
            Err(fault) => return Err(Error::System(fault)),
        }
        let follows = match Record::read(&journal.buffer[..len]) {
            Ok(record) => record.follows,
            Err(_) => return Ok(None),
        };
        Ok(if self.follows.is_none_or(|before| before == follows) { Some(len) } else { None })
    }

    /// Where the reading is: where the next record would begin, and the chain hash of the one before it. Once
    /// the reading has ended, that is the tail.
    #[must_use]
    pub fn end(&self) -> (Place, Option<Hash128>) {
        (self.at, self.follows)
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{BLOCK, ZEROS, zero};
    use crate::system::{Fault, File};

    /// Bytes written in place, never longer or shorter, by a system that punches holes or one that refuses to, and how
    /// many were written.
    struct Written {
        bytes: Vec<u8>,
        punches: bool,
        written: u64,
    }

    impl File for Written {
        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }

        fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
            if let Some(fault) = Fault::past_the_end(at, into.len(), self.len()) {
                return Err(fault);
            }
            into.copy_from_slice(&self.bytes[at as usize..at as usize + into.len()]);
            Ok(())
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            if let Some(fault) = Fault::past_the_end(at, bytes.len(), self.len()) {
                return Err(fault);
            }
            self.bytes[at as usize..at as usize + bytes.len()].copy_from_slice(bytes);
            self.written += bytes.len() as u64;
            Ok(())
        }

        fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
            if !self.punches {
                return Err(Fault::Io(95));
            }
            if at.checked_add(len).is_none_or(|end| end > self.len()) {
                return Err(Fault::PastTheEnd { at, len, file: self.len() });
            }
            self.bytes[at as usize..(at + len) as usize].fill(0);
            Ok(())
        }

        fn grow(&mut self, _: u64) -> Result<(), Fault> {
            Err(Fault::Full)
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

    /// Zeroing makes the bytes asked for zeros and leaves every other as it was, whether the system punches holes or
    /// zeros are written in their place: from and to the middle of a block, a block's edge and the file's ends, within
    /// a block and over many, and over more than one write of zeros. Where the system punches, the whole blocks are
    /// punched, and zeros are written over no more than the part of a block at each end.
    #[test]
    #[cfg_attr(miri, ignore = "hours under Miri, for every byte of every case: it holds no unsafe code")]
    fn zeroing_makes_zeros_of_what_is_asked_and_of_nothing_else() {
        let size = 2 * ZEROS.len() as u64 + 3 * BLOCK + 123;
        let edge = ZEROS.len() as u64;
        // From the furthest in: one that starts at nothing comes last.
        let ats = [70_001, edge + 1, edge, edge - 1, BLOCK + 1, BLOCK, BLOCK - 1, 1, 0];
        // From the longest: one over more than one write of zeros comes first.
        let lens = [140_000, 70_000, edge + 1, edge, 2 * BLOCK, BLOCK + 1, BLOCK, BLOCK - 1, 100, 1, 0];
        for punches in [false, true] {
            for at in ats {
                for len in [size - at].into_iter().chain(lens).filter(|len| at + len <= size) {
                    let mut file = Written { bytes: alloc::vec![0xaa; size as usize], punches, written: 0 };
                    assert_eq!(zero(&mut file, at, len), Ok(()), "{at} for {len}, punches {punches}");
                    let (at, end) = (at as usize, (at + len) as usize);
                    let wrong = file
                        .bytes
                        .iter()
                        .enumerate()
                        .position(|(n, byte)| *byte != if (at..end).contains(&n) { 0 } else { 0xaa });
                    assert_eq!(wrong, None, "{at} for {len}, punches {punches}");
                    let most = if punches { len.min(2 * (BLOCK - 1)) } else { len };
                    assert!(file.written <= most, "{at} for {len}, punches {punches}: {} written", file.written);
                }
            }
        }
    }
}
