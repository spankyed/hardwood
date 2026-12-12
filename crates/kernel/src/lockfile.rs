//! The lock file's memory: which word holds what, and the calls that read and write each.
//!
//! What the words are for is `docs/design.md`'s (Commit, durability and recovery; Where the roots live; A sync
//! that fails); in what order a commit stores them is the commit's. Here is only where each is and how a value is
//! packed into it, so that every process reads what every other wrote.
//!
//! | word | holds |
//! | --- | --- |
//! | 0 | the layout: `hwlock` and its version, written last when the memory is laid out |
//! | 1, 2 | which database this is, as the data file's header and every segment's say it |
//! | 3 | the generation, its top bit the poison flag |
//! | 4 | bit 0: which copy of the writer's words is in use. Bit 1: a commit is in progress. The rest zero |
//! | 5 ..= 22 | the first copy of the writer's words |
//! | 23 ..= 40 | the second |
//! | 41 | the root word: the catalog's root page in its low 48 bits and its height above them, or zero for none |
//! | 42 | the committed sequence number |
//! | 43 | the durable sequence number |
//! | 44 | the newest checkpoint's sequence number |
//! | 45 | the one before it |
//! | 46 | the session's epoch in its low 32 bits; bit 32, whether its epoch commit is known synced; bit 33, that the epoch is to begin at the session's first write and has no record yet; zero before it has one |
//! | 47 | the wake word |
//! | 48 | where the durable number's record ends, as the journal's tail was when that number was noted: the segment in the top 24 bits and how far into it in the low 40; zero for the head of segment 0 |
//! | 49 | where the newest checkpoint's commit's record ends, as word 48 is laid out |
//! | 50 | where the record of the commit of the checkpoint before it ends |
//! | 51 | the first commit a checkpoint was noted to be taken of, or zero for none |
//! | 52 | which of the 64 entries are leased, a bit each |
//! | 53 ..= 244 | the entries, three words each: whose, its extent's first page, and how many pages |
//! | 245 | the membership word: added to by one by a process that makes a block of reader slots, before any slot in it is marked, and by one that forgets another's own lock file; set nowhere else, so it only grows |
//! | 246 | why the writer lock is held, marked by whoever takes it before it looks at anything: 1 to vouch, 2 for anything else, zero before anybody has; never cleared, so it says why the last taker took it |
//! | 247 | the durable sequence number the newest record the copy in use ends at carries, stored after the switch that publishes it: a value older than the record's only has a vouch appended that was not wanted |
//! | 248 | how many processes wait behind a vouch: added to by one before it reads the wake word and the holder word to wait by them, taken from once it stops; a taker of the writer lock that marks it wakes them only while this is not zero, and one left raised by a waiter that died costs a wake at each mark and nothing else |
//! | 249 | how many times the writer lock has been taken: added to by one by every taker as it marks, before it looks at anything, and set nowhere else, so a taker that finds it as its own last take left it knows nobody has held the lock since |
//!
//! A copy of the writer's words, from its first:
//!
//! | word | holds |
//! | --- | --- |
//! | 0 | the commit's sequence number |
//! | 1, 2 | where the journal's tail is: its segment and how far into it |
//! | 3, 4 | the chain hash of the record before the tail, or zero for none |
//! | 5 ..= 11 | the catalog's root as a branch entry holds a child: its page in the low 48 bits of the first word and its height above them, then its checksum, stamp, interval, count and the two halves of its hash; zero for none |
//! | 12, 13 | the content hash as of the commit |
//! | 14 ..= 17 | where what the commit says of the file's space is written: its first page, how many bytes, and the two halves of their hash; zero for none |
//!
//! Every number is a word or a part of one, and a hash is two words, its first eight bytes in the first, least
//! significant byte first. After a restart the memory may hold anything, and nothing here is read before it has
//! been laid out ([`LockFile::lay_out`]).
//!
//! Reader slots are not here: each process's are in its own lock file (`readers`).
//!
//! An entry that is leased is three words, whose it is and which extent. They are stored in any order and then its bit, all
//! under the writer lock, and nothing but the bit says that it is one.

use hardwood_format::PageNumber;
use hardwood_format::branch::Child;
use hardwood_format::file::Database;
use hardwood_format::hash::Hash128;
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;

use crate::journal::Place;
use crate::space::Extent;
use crate::system::Shared;

/// What word 0 holds once the memory is laid out: `hwlock`, then the layout's version in the last two bytes.
pub const LAYOUT: u64 = u64::from_le_bytes(*b"hwlock\x05\x00");

const DATABASE: usize = 1;
/// The generation and the poison flag, by its place: stored as a recovery ends, and as the file is laid out; swapped as
/// the session is poisoned. A watcher that tells a recovery by its end reads it, as [`WAKE`] is read.
pub const GENERATION: usize = 3;
const STATE: usize = 4;
const COPIES: [usize; 2] = [5, 23];
const ROOT: usize = 41;
const COMMITTED: usize = 42;
const DURABLE: usize = 43;
const CHECKPOINT: usize = 44;
const PREVIOUS: usize = 45;
const EPOCH: usize = 46;
/// The wake word, by its place: what a process waits on and wakes.
pub const WAKE: usize = 47;
const DURABLE_AT: usize = 48;
const CHECKPOINT_AT: usize = 49;
const PREVIOUS_AT: usize = 50;
/// The first commit a checkpoint was noted to be taken of.
const FIRST: usize = 51;
const LEASED: usize = 52;
const ENTRIES: usize = 53;
/// How many extents may be leased at once.
pub const LEASES: usize = 64;
/// The membership word.
const MEMBERS: usize = ENTRIES + 3 * LEASES;
/// Why the writer lock is held: [`Holder`].
const HOLDER: usize = MEMBERS + 1;
/// What the newest record published carries of the durable number.
const CARRIED: usize = MEMBERS + 2;
/// How many wait behind a vouch.
const WAITING: usize = MEMBERS + 3;
/// How many times the writer lock has been taken: every taker adds one as it marks, before anything else, so one that
/// finds it as its own last take left it knows nobody has held the lock since (W11, `models/room.rs`).
const TAKES: usize = MEMBERS + 4;
/// How many of a place's word's bits are how far into its segment it is.
const AT_BITS: u32 = 40;

/// How many words a copy of the writer's words is.
const COPY: usize = 18;

/// The poison flag, a bit of the generation's word.
const POISONED: u64 = 1 << 63;
/// Bit 0 of the state word: the copy in use.
const IN_USE: u64 = 1;
/// Bit 1: a commit is in progress.
const IN_PROGRESS: u64 = 2;
/// Bit 32 of the epoch word: its epoch commit is known synced.
const SYNCED: u64 = 1 << 32;
/// Bit 33: the epoch is to begin at the session's first write.
const PENDING: u64 = 1 << 33;
/// The low 48 bits of a word that holds a page and a height.
const PAGE: u64 = (1 << 48) - 1;

/// The generation: how many recoveries this lock file has seen, and whether a sync has failed since the last.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Generation {
    /// The number, which only rises.
    pub number: u64,
    /// A sync has failed, and the session is to be recovered.
    pub poisoned: bool,
}

/// What the state word says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    /// Which copy of the writer's words is in use: 0 or 1.
    pub in_use: usize,
    /// A commit is in progress.
    pub in_progress: bool,
}

/// Why the writer lock is held, as its taker marks it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Holder {
    /// To append a vouching record: a look and an append, with no sync and no caller's code.
    Vouch = 1,
    /// For anything else: a write, a sync's round, a checkpoint, a recovery.
    Other = 2,
}

/// The writer's words: what a commit leaves for the next writer, and readers do not read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Words {
    /// The commit's sequence number.
    pub committed: Seq,
    /// Where the journal's tail is.
    pub tail: Place,
    /// The chain hash of the record before the tail, if there is one.
    pub chain: Option<Hash128>,
    /// The catalog's root as a branch entry holds a child, and how many levels the catalog has: none if the
    /// commit has no tree.
    pub catalog: Option<(Child, u8)>,
    /// The content hash as of the commit.
    pub content: Hash128,
    /// Where what the commit says of the file's space is written: none before anything is committed.
    pub space: Option<Spill>,
}

/// The lock file's memory, laid out.
#[derive(Debug)]
pub struct LockFile<S: Shared> {
    shared: S,
}

impl<S: Shared> LockFile<S> {
    /// How many words it is.
    pub const WORDS: usize = TAKES + 1;

    /// The memory a system handed out for [`LockFile::WORDS`] words.
    ///
    /// # Panics
    ///
    /// If it is another number of words.
    pub fn new(shared: S) -> LockFile<S> {
        assert_eq!(shared.words(), Self::WORDS, "the lock file's memory is of another number of words");
        LockFile { shared }
    }

    /// The memory as the system handed it out.
    pub fn shared(&self) -> &S {
        &self.shared
    }

    /// Whether the memory is laid out, and for this database.
    pub fn is_laid_out_for(&self, database: Database) -> bool {
        self.shared.load(0) == LAYOUT && self.database() == database
    }

    /// Lay the memory out for `database`, as it is when nothing has been committed: every word zero but the
    /// database's, and the layout's last.
    ///
    /// The generation is zero again with the rest. design.md has it raised at every recovery and never set back,
    /// which is of processes attached across a recovery; memory is laid out only by an opener that has found, by
    /// their locks, that nobody is there, so no process holds an older generation to compare with.
    pub fn lay_out(&self, database: Database) {
        self.shared.store(0, 0);
        for word in 1..Self::WORDS {
            self.shared.store(word, 0);
        }
        let (first, second) = halves(database);
        self.shared.store(DATABASE, first);
        self.shared.store(DATABASE + 1, second);
        self.shared.store(0, LAYOUT);
    }

    /// Which database the memory says it is of.
    pub fn database(&self) -> Database {
        whole(self.shared.load(DATABASE), self.shared.load(DATABASE + 1))
    }

    /// The generation.
    pub fn generation(&self) -> Generation {
        let word = self.shared.load(GENERATION);
        Generation { number: word & !POISONED, poisoned: word & POISONED != 0 }
    }

    /// Set the poison flag, keeping the generation, and say the generation it was set in.
    pub fn poison(&self) -> Generation {
        let mut word = self.shared.load(GENERATION);
        loop {
            match self.shared.swap(GENERATION, word, word | POISONED) {
                Ok(_) => return Generation { number: word & !POISONED, poisoned: true },
                Err(now) => word = now,
            }
        }
    }

    /// End a recovery: the generation one more than `from`, and the flag clear, in one store.
    pub fn recovered(&self, from: Generation) {
        self.shared.store(GENERATION, (from.number + 1) & !POISONED);
    }

    /// What the state word says.
    pub fn state(&self) -> State {
        let word = self.shared.load(STATE);
        State { in_use: (word & IN_USE) as usize, in_progress: word & IN_PROGRESS != 0 }
    }

    /// Say a commit is in progress, the copy in use as it is.
    pub fn begin(&self) {
        let in_use = self.shared.load(STATE) & IN_USE;
        self.shared.store(STATE, in_use + IN_PROGRESS);
    }

    /// Make the other copy the one in use, the commit still in progress: the one store that publishes the
    /// writer's words.
    pub fn switch(&self) {
        let in_use = self.shared.load(STATE) & IN_USE;
        self.shared.store(STATE, (in_use ^ IN_USE) + IN_PROGRESS);
    }

    /// Say no commit is in progress, the copy in use as it is.
    pub fn clear(&self) {
        let in_use = self.shared.load(STATE) & IN_USE;
        self.shared.store(STATE, in_use);
    }

    /// What a copy of the writer's words says.
    ///
    /// # Panics
    ///
    /// If `which` is neither 0 nor 1.
    pub fn words(&self, which: usize) -> Words {
        let at = COPIES[which];
        let word = |offset: usize| self.shared.load(at + offset);
        let chain = whole(word(3), word(4));
        let catalog = match word(5) {
            0 => None,
            first => {
                let page = PageNumber::new(first & PAGE).expect("48 bits are a page number");
                let checksum = u32::try_from(word(6)).unwrap_or(u32::MAX);
                let (stamp, interval) =
                    (Seq::from_bytes(word(7).to_le_bytes()), Seq::from_bytes(word(8).to_le_bytes()));
                let hash = whole(word(10), word(11));
                let child = Child { page, checksum, stamp, interval, count: word(9), hash };
                Some((child, (first >> 48) as u8))
            }
        };
        let space = match word(14) {
            0 => None,
            page => Some(Spill {
                page: PageNumber::new(page & PAGE).expect("48 bits are a page number"),
                len: word(15),
                hash: whole(word(16), word(17)),
                head: false,
            }),
        };
        Words {
            committed: Seq::from_bytes(word(0).to_le_bytes()),
            tail: Place { segment: word(1), at: word(2) },
            chain: (chain != [0; 16]).then_some(chain),
            catalog,
            content: whole(word(12), word(13)),
            space,
        }
    }

    /// Write a copy of the writer's words. It is read whole only once nothing writes it: a commit writes the
    /// copy not in use.
    ///
    /// # Panics
    ///
    /// If `which` is neither 0 nor 1, the catalog's height is 0 (a catalog has a root only if it has a level), or
    /// the space is said to be in page 0.
    pub fn write_words(&self, which: usize, words: &Words) {
        let at = COPIES[which];
        let mut all = [0; COPY];
        all[0] = u64::from_le_bytes(words.committed.to_bytes());
        all[1] = words.tail.segment;
        all[2] = words.tail.at;
        (all[3], all[4]) = halves(words.chain.unwrap_or_default());
        if let Some((child, height)) = words.catalog {
            assert!(height > 0, "a catalog with a root has at least one level");
            all[5] = child.page.get() + (u64::from(height) << 48);
            all[6] = u64::from(child.checksum);
            all[7] = u64::from_le_bytes(child.stamp.to_bytes());
            all[8] = u64::from_le_bytes(child.interval.to_bytes());
            all[9] = child.count;
            (all[10], all[11]) = halves(child.hash);
        }
        (all[12], all[13]) = halves(words.content);
        if let Some(space) = words.space {
            assert!(space.page.get() > 0, "page 0 is the file's own");
            all[14] = space.page.get();
            all[15] = space.len;
            (all[16], all[17]) = halves(space.hash);
        }
        for (offset, value) in all.into_iter().enumerate() {
            self.shared.store(at + offset, value);
        }
    }

    /// The committed number and where its record ends, read without the writer lock (`publish.rs`): the number, then
    /// the copy in use, then the number again, taken only if it has not moved and is the one the copy names. A copy is
    /// written only while it is not in use, and the copy in use for a commit is written again only by the writer two
    /// commits on, after the commit between is numbered: a number that has not moved, and a copy that names it, is a
    /// copy no writer was writing. None if a commit was being published as they were read, or its writer died
    /// part-way.
    pub fn noted(&self) -> Option<(Seq, Place)> {
        let committed = self.shared.load(COMMITTED);
        let at = COPIES[self.state().in_use];
        let (named, segment, place) = (self.shared.load(at), self.shared.load(at + 1), self.shared.load(at + 2));
        (named == committed && self.shared.load(COMMITTED) == committed)
            .then(|| (Seq::from_bytes(committed.to_le_bytes()), Place { segment, at: place }))
    }

    /// The root word: the catalog's root page and its height, if the committed tree has a catalog.
    pub fn root(&self) -> Option<(PageNumber, u8)> {
        match self.shared.load(ROOT) {
            0 => None,
            word => Some((PageNumber::new(word & PAGE).expect("48 bits are a page number"), (word >> 48) as u8)),
        }
    }

    /// Store the root word.
    ///
    /// # Panics
    ///
    /// If the height is 0.
    pub fn store_root(&self, root: Option<(PageNumber, u8)>) {
        let word = root.map_or(0, |(page, height)| {
            assert!(height > 0, "a catalog with a root has at least one level");
            page.get() + (u64::from(height) << 48)
        });
        self.shared.store(ROOT, word);
    }

    /// The committed sequence number.
    pub fn committed(&self) -> Seq {
        Seq::from_bytes(self.shared.load(COMMITTED).to_le_bytes())
    }

    /// Store the committed sequence number.
    pub fn store_committed(&self, seq: Seq) {
        self.shared.store(COMMITTED, u64::from_le_bytes(seq.to_bytes()));
    }

    /// The durable sequence number.
    pub fn durable(&self) -> Seq {
        Seq::from_bytes(self.shared.load(DURABLE).to_le_bytes())
    }

    /// Raise the durable sequence number to `seq`, if it is not already as far: it only rises, whoever else
    /// raises it meanwhile. Say what it is after.
    pub fn raise_durable(&self, seq: Seq) -> Seq {
        let to = u64::from_le_bytes(seq.to_bytes());
        let mut word = self.shared.load(DURABLE);
        loop {
            let raised = word.max(to);
            if raised == word {
                return Seq::from_bytes(word.to_le_bytes());
            }
            match self.shared.swap(DURABLE, word, raised) {
                Ok(_) => return Seq::from_bytes(raised.to_le_bytes()),
                Err(now) => word = now,
            }
        }
    }

    /// Set the durable sequence number where it is, down as well as up: what a recovery does, which publishes
    /// the durable number it found.
    pub fn store_durable(&self, seq: Seq) {
        self.shared.store(DURABLE, u64::from_le_bytes(seq.to_bytes()));
    }

    /// Where the durable number's record ends: where to vouch from. It is stored after the number has risen, by
    /// whoever raised it, so it may be behind the number and is never ahead of it.
    pub fn durable_at(&self) -> Place {
        place(self.shared.load(DURABLE_AT))
    }

    /// Store where the durable number's record ends.
    ///
    /// # Panics
    ///
    /// If the segment is past 24 bits or the place past 40.
    pub fn store_durable_at(&self, at: Place) {
        self.shared.store(DURABLE_AT, word(at));
    }

    /// Where the records of the commits of the newest checkpoint and of the one before it end: what the journal
    /// is trimmed up to.
    pub fn checkpoint_places(&self) -> (Place, Place) {
        (place(self.shared.load(CHECKPOINT_AT)), place(self.shared.load(PREVIOUS_AT)))
    }

    /// Store where the records of the commits of the newest checkpoint and of the one before it end, the one
    /// before first.
    ///
    /// # Panics
    ///
    /// As [`LockFile::store_durable_at`].
    pub fn store_checkpoint_places(&self, newest: Place, previous: Place) {
        self.shared.store(PREVIOUS_AT, word(previous));
        self.shared.store(CHECKPOINT_AT, word(newest));
    }

    /// The newest checkpoint's sequence number and the one before it.
    pub fn checkpoints(&self) -> (Seq, Seq) {
        let seq = |word: usize| Seq::from_bytes(self.shared.load(word).to_le_bytes());
        (seq(CHECKPOINT), seq(PREVIOUS))
    }

    /// Store the newest checkpoint and the one before it. The one before is stored first, so that one read
    /// between the two stores finds the newest as it was and the one before as it is to be: never a newest
    /// older than the one before.
    pub fn store_checkpoints(&self, newest: Seq, previous: Seq) {
        self.shared.store(PREVIOUS, u64::from_le_bytes(previous.to_bytes()));
        self.shared.store(CHECKPOINT, u64::from_le_bytes(newest.to_bytes()));
    }

    /// The first commit a checkpoint was noted to be taken of since the lock file was laid out: what is held until one
    /// is published.
    pub fn first_noted(&self) -> Seq {
        Seq::from_bytes(self.shared.load(FIRST).to_le_bytes())
    }

    /// Store the first commit a checkpoint is to be taken of.
    pub fn store_first_noted(&self, seq: Seq) {
        self.shared.store(FIRST, u64::from_le_bytes(seq.to_bytes()));
    }

    /// The entries that are leased: each entry's place, whose it is, and its extent.
    pub fn leases(&self) -> impl Iterator<Item = (usize, u64, Extent)> + '_ {
        let leased = self.shared.load(LEASED);
        (0..LEASES).filter(move |entry| leased & 1 << entry != 0).map(|entry| {
            let word = |nth: usize| self.shared.load(ENTRIES + 3 * entry + nth);
            (entry, word(0), (word(1), word(2)))
        })
    }

    /// Lease an extent in an entry that is not, and say which: none if every entry is. Under the writer lock.
    pub fn lease(&self, whose: u64, (first, pages): Extent) -> Option<usize> {
        let leased = self.shared.load(LEASED);
        let entry = leased.trailing_ones() as usize;
        if entry == LEASES {
            return None;
        }
        for (nth, word) in [whose, first, pages].into_iter().enumerate() {
            self.shared.store(ENTRIES + 3 * entry + nth, word);
        }
        self.shared.store(LEASED, leased | 1 << entry);
        Some(entry)
    }

    /// End an entry's lease, and change nothing else. Under the writer lock.
    pub fn end_lease(&self, entry: usize) {
        self.shared.store(LEASED, self.shared.load(LEASED) & !(1 << entry));
    }

    /// The session's epoch, and whether its epoch commit is known synced: none before it has one.
    pub fn epoch(&self) -> Option<(u32, bool)> {
        match self.shared.load(EPOCH) {
            word if word == 0 || word & PENDING != 0 => None,
            word => Some((word as u32, word & SYNCED != 0)),
        }
    }

    /// The epoch the session is to begin at its first write, if it has not begun it: what a recovery that found
    /// nobody there leaves, since an open syncs nothing.
    pub fn pending_epoch(&self) -> Option<u32> {
        let word = self.shared.load(EPOCH);
        (word & PENDING != 0).then_some(word as u32)
    }

    /// The session's epoch, begun or to be begun at its first write, read in one load: none before it has one.
    pub fn session_epoch(&self) -> Option<u32> {
        match self.shared.load(EPOCH) {
            0 => None,
            word => Some(word as u32),
        }
    }

    /// Say that the session is to begin `epoch` at its first write.
    ///
    /// # Panics
    ///
    /// If the epoch is 0.
    pub fn store_pending_epoch(&self, epoch: u32) {
        assert!(epoch > 0, "epoch 0 is no session's");
        self.shared.store(EPOCH, u64::from(epoch) + PENDING);
    }

    /// Store the session's epoch, and whether its epoch commit is known synced.
    ///
    /// # Panics
    ///
    /// If the epoch is 0: the first is 1, since a session's is one more than any the journal holds.
    pub fn store_epoch(&self, epoch: u32, synced: bool) {
        assert!(epoch > 0, "epoch 0 is no session's");
        self.shared.store(EPOCH, u64::from(epoch) + if synced { SYNCED } else { 0 });
    }

    /// Mark why this process holds the writer lock, as it takes it and before it looks at anything, and bump the wake
    /// word: one that waits behind a vouch reads the word again, and leaves the record to any other holder
    /// (`docs/track.md`, D2c). Stored before the durable number is loaded, as a sync stores the durable number
    /// before it loads this: the memory is sequentially consistent ([`Shared`]). Whether anybody waits, whom the
    /// marker is to wake: a waiter is counted before it reads the two words it waits by, and the count is loaded
    /// after both are stored, so either the marker sees the waiter or the waiter sees the mark.
    #[must_use]
    pub fn mark(&self, holder: Holder) -> bool {
        self.shared.store(HOLDER, holder as u64);
        self.bump_wake();
        self.shared.load(WAITING) != 0
    }

    /// Count a take of the writer lock, as the taker marks it and before anything else (word 249, `TAKES`), and say
    /// how many there had been. Where that is as many as this process's own last take left, nobody has held the lock
    /// since.
    pub fn take(&self) -> u64 {
        self.shared.add(TAKES, 1)
    }

    /// Count this process among those that wait behind a vouch, before it reads the words it waits by
    /// ([`LockFile::mark`]).
    pub fn begin_waiting(&self) {
        self.shared.add(WAITING, 1);
    }

    /// Count this process no longer among those that wait behind a vouch.
    pub fn end_waiting(&self) {
        self.shared.add(WAITING, u64::MAX);
    }

    /// How many processes wait behind a vouch, as [`LockFile::mark`] loads it.
    #[must_use]
    pub fn waiting(&self) -> u64 {
        self.shared.load(WAITING)
    }

    /// Why the last to take the writer lock took it: none if nobody has since the memory was laid out.
    pub fn holder(&self) -> Option<Holder> {
        match self.shared.load(HOLDER) {
            1 => Some(Holder::Vouch),
            2 => Some(Holder::Other),
            _ => None,
        }
    }

    /// The durable number the newest record published carries.
    pub fn carried(&self) -> Seq {
        Seq::from_bytes(self.shared.load(CARRIED).to_le_bytes())
    }

    /// Store the durable number the newest record published carries, after the switch that publishes it.
    pub fn store_carried(&self, seq: Seq) {
        self.shared.store(CARRIED, u64::from_le_bytes(seq.to_bytes()));
    }

    /// The wake word.
    pub fn wake(&self) -> u64 {
        self.shared.load(WAKE)
    }

    /// Bump the wake word, and say what it held.
    pub fn bump_wake(&self) -> u64 {
        self.shared.add(WAKE, 1)
    }

    /// The membership word: a writer that loads it as it was when it last listed the processes knows of every block
    /// of reader slots there is (`readers`, the membership word).
    pub fn members(&self) -> u64 {
        self.shared.load(MEMBERS)
    }

    /// Add one to the membership word: a block of reader slots is made, or a process's own lock file forgotten. In
    /// 64 bits it comes round to a value a writer kept only after 2^64 more, which is ruled out by its width.
    pub fn join_members(&self) {
        self.shared.add(MEMBERS, 1);
    }
}

/// A place in the journal as one word: the segment in the top 24 bits, how far into it in the low 40.
fn word(at: Place) -> u64 {
    assert!(at.segment < 1 << (64 - AT_BITS) && at.at < 1 << AT_BITS, "a place is a word");
    (at.segment << AT_BITS) + at.at
}

/// A word as a place in the journal: zero is the head of segment 0.
fn place(word: u64) -> Place {
    match word {
        0 => Place::head(0),
        word => Place { segment: word >> AT_BITS, at: word & ((1 << AT_BITS) - 1) },
    }
}

/// Sixteen bytes as two words, the first eight in the first.
fn halves(bytes: [u8; 16]) -> (u64, u64) {
    let (first, second) = bytes.split_at(8);
    (
        u64::from_le_bytes(first.try_into().expect("eight bytes")),
        u64::from_le_bytes(second.try_into().expect("eight bytes")),
    )
}

/// Two words as sixteen bytes.
fn whole(first: u64, second: u64) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&first.to_le_bytes());
    bytes[8..].copy_from_slice(&second.to_le_bytes());
    bytes
}
