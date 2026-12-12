//! A commit, by any process: the writer lock, the in-progress word, the pages and the space, the record, and the
//! commit published in the lock file.
//!
//! `docs/design.md` (Commit) is the protocol, and the models are its proof: `journal.rs` of the record as the
//! commit point and of a writer that finds another's dead one, `publish.rs` of the two copies of the writer's
//! words and the root word stored after the switch. Here it is done over a [`System`], in this order, under the
//! writer lock:
//!
//! 1. If the in-progress word is set, a writer died part-way: mend first, as below.
//! 2. Follow the commit the copy in use names, if another process made it.
//! 3. Set the in-progress word, and run the write.
//! 4. Write its pages and what it says of the space (`tree`), with no sync.
//! 5. Append its record. That is the commit point. A refused append leaves the outcome unknown, so it poisons
//!    the session (design.md, A sync that fails; K8 recovers).
//! 6. Publish: the commit's words into the copy not in use, the switch, the root word and the committed number
//!    from that copy, then clear the word, bump the wake word, wake, and let the lock go.
//!
//! **A writer that finds the word set** stores the root word and the committed number again from the copy in
//! use, since one that died after its switch published to the next writer and not yet to readers. It reads the
//! journal from that copy's tail. A whole record there that follows is a commit, and is replayed through the
//! write path, held to the content hash it carries, and published. Anything else there is written over.
//!
//! **A sync** notes under the writer lock and syncs outside it (design.md, Durability): it publishes as durable
//! what its process vouches for, and appends again what it cannot. **An epoch** begins under the writer lock with
//! its record, synced, and its epoch commit, before the session's first write; a writer that died between them
//! leaves the next to begin it again. A number is answered durable, lost or not yet by its own epoch.
//!
//! **Opening** (design.md, Recovery) joins a session somebody has open, or recovers a database nobody has: from
//! the newest checkpoint whose tree verifies or the one before, replaying the journal after it.
//!
//! **A reader** holds a snapshot by a slot of its own (`readers`), and reads the commit the root word names
//! through a tree of its own; a writer looks at every slot once a transaction, under the writer lock, before it
//! reuses anything, and holds back what the oldest reader reads.
//!
//! **A sync that fails** poisons the session, and a process recovers it with every other attached
//! ([`Hold::recover`]): the generation it raises expires them.
//!
//! **A transaction larger than a record** is a series of records, parts and then its commit, each of whole
//! operations; the parts are appended before anything is committed, and are dead without their commit.
//!
//! A write that has more nodes in memory than a bound spills them to pages of its own (`tree`, design.md, A
//! spill).
//!
//! What is not here yet: a value too large for any record, which is staged (stage 4).

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;
use core::fmt;
use core::ops::Bound;

use hardwood_format::file::Database;
use hardwood_format::hash::{Blake3, Hash128};
use hardwood_format::journal::{Kind, Op, Record};
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};

use crate::journal::{self, Journal, Place};
use crate::lockfile::{Holder, LEASES, LockFile, WAKE, Words};
use crate::readers::{self, Started};
use crate::space::Extent;
use crate::store::{self, Store};
use crate::system::{Fault, File, How, Lock, Shared, System};
use crate::tracked;
use crate::tree::{self, At, Db};

/// Why a commit was not made, or was made and not known to be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The system refused, before the commit point: nothing was committed.
    System(Fault),
    /// The tree refused the write, or could not be read: nothing was committed.
    Tree(tree::Error),
    /// The journal could not be read or written as it is.
    Journal(journal::Error),
    /// The write did more than one record holds.
    TooLarge,
    /// The record's append was refused part-way: it may be whole on the medium, and then it is a commit. The
    /// session is poisoned.
    Unknown,
    /// The session is poisoned: a sync or an append has failed, and it is to be recovered.
    Poisoned,
    /// The lock file is not laid out for this database.
    NotLaidOut,
    /// A dead writer's record, replayed, does not come to the content hash it carries: a kernel's fault.
    Replayed {
        /// The commit it is of.
        seq: Seq,
    },
    /// Neither the newest checkpoint the journal records nor the one before it verifies: the database is refused.
    NoCheckpoint,
    /// A reader's snapshot was marked expired, or the generation its process attached under is over: what it read
    /// may not have been its snapshot's, and is not answered; a process whose generation is over neither reads nor
    /// writes, and attaches again.
    Expired,
    /// Every entry of the lock file that leases an extent is taken, by processes that are there.
    NoLease,
    /// A write links a value that is not within an extent this process leased, or two within one.
    NotLeased,
    /// A write begun from a read ([`Hold::begin_from`]) found that a commit since the read's snapshot changed what it
    /// read. The write is given up.
    Changed,
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Error {
        Error::System(fault)
    }
}

impl From<tree::Error> for Error {
    fn from(error: tree::Error) -> Error {
        Error::Tree(error)
    }
}

impl From<journal::Error> for Error {
    fn from(error: journal::Error) -> Error {
        match error {
            journal::Error::System(fault) => Error::System(fault),
            other => Error::Journal(other),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::System(fault) => write!(f, "{fault}"),
            Error::Tree(error) => write!(f, "{error:?}"),
            Error::Journal(error) => write!(f, "{error}"),
            Error::TooLarge => write!(f, "a write did more than a record holds"),
            Error::Unknown => write!(f, "the record's append failed: the commit may or may not be made"),
            Error::Poisoned => write!(f, "the session is to be recovered"),
            Error::NotLaidOut => write!(f, "the lock file is not laid out for this database"),
            Error::Replayed { seq } => write!(f, "commit {seq:?} replayed is not what its record says"),
            Error::NoCheckpoint => write!(f, "neither the newest checkpoint nor the one before it verifies"),
            Error::Expired => write!(f, "the snapshot expired"),
            Error::NoLease => write!(f, "every lease is taken"),
            Error::NotLeased => write!(f, "a value linked is not within a lease of this process's"),
            Error::Changed => write!(f, "a commit since the snapshot changed what it read"),
        }
    }
}

impl core::error::Error for Error {}

/// Whether a commit is durable, as a caller that holds its sequence number is answered (`docs/design.md`, A
/// number is answered by its own epoch).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Durability {
    /// Its commit is on the medium, and a loss of power does not take it.
    Durable,
    /// Its commit was lost, and never will be durable.
    Lost,
    /// Neither is known yet.
    NotYet,
}

/// A record recovery read: where it ends, what it is, the epoch and durable number it carries, and what it did.
struct Read {
    end: Place,
    kind: Kind,
    epoch: u32,
    durable: Seq,
    ops: Vec<tree::Done>,
}

/// What the journal holds, read as a recovery reads it before anything is replayed: every record to where the last
/// whole transaction ends, the checkpoints whose commit's record was read, newest first and but for those a session
/// passed over, and what is held before the newest. Nothing is written: a recovery and an open that writes nothing
/// read it alike, so the two find the same checkpoint (`docs/design.md`, Recovery and Read-only media).
struct Found<F: File> {
    journal: Journal<F>,
    begins: Place,
    read: Vec<Read>,
    tail: (Place, Option<Hash128>),
    /// Each commit read, by its number, and where its record ends.
    commits: Vec<(Seq, Place)>,
    checkpoints: Vec<(Seq, Kind)>,
    before: Seq,
}

fn found<S: System>(
    system: &mut S,
    database: Database,
    segment: u64,
    stands_on: Option<(Seq, Seq)>,
) -> Result<Found<S::File>, Error> {
    let mut journal = Journal::open(system, database, segment)?;
    let begins = journal.tail();
    let mut read: Vec<Read> = Vec::new();
    // The tail is where the last transaction ended: the records of one its writer did not finish are written
    // over, and never stepped past.
    let (tail, chain) = {
        let mut reading = journal.read();
        let mut ended = reading.end();
        while let Some((_, record)) = reading.next(system)? {
            let ops: Option<Vec<tree::Done>> = record.ops().map(|op| tree::Done::of(&op)).collect();
            let (kind, epoch, durable) = (record.kind, record.epoch, record.durable);
            let end = reading.end();
            if !matches!(kind, Kind::Part | Kind::Seal { .. }) {
                ended = end;
            }
            read.push(Read { end: end.0, kind, epoch, durable, ops: ops.unwrap_or_default() });
        }
        ended
    };
    // Each commit read, by its number, and where its record ends.
    let commits: Vec<(Seq, Place)> = read
        .iter()
        .filter_map(|record| match record.kind {
            Kind::Commit { seq, .. } => Some((seq, record.end)),
            _ => None,
        })
        .collect();
    let ends = |seq: Seq| commits.iter().find(|(at, _)| *at == seq).map(|(_, end)| *end);
    // The checkpoints whose commit's record was read, newest commit first, but for those a session passed over: one
    // before an epoch record that stands on an older was published to nobody, or did not verify, and nothing holds it
    // since.
    let mut checkpoints: Vec<(Seq, Kind)> = Vec::new();
    // What the last epoch's session stood on, and what was held before that.
    let mut stood = None;
    for record in &read {
        match record.kind {
            Kind::Epoch { stands_on, before } => {
                checkpoints.retain(|(seq, _)| *seq <= stands_on);
                stood = Some((stands_on, before));
            }
            Kind::Checkpoint { seq, .. } if ends(seq).is_some() && stands_on.is_none_or(|(on, _)| seq <= on) => {
                // Taken again of the same commit, the last is the one whose pages are there: a recovery since the
                // other fell back from it.
                checkpoints.retain(|(other, _)| *other != seq);
                checkpoints.push((seq, record.kind));
                stood = stood.filter(|(on, _)| *on != seq);
            }
            _ => {}
        }
    }
    checkpoints.sort_by_key(|(seq, _)| core::cmp::Reverse(*seq));
    // What is held before the newest: what its record says, or what the lock file or the last epoch record does of
    // what a session stands on. The next older may be one nothing holds.
    let before = match checkpoints.first() {
        Some((newest, Kind::Checkpoint { before, .. })) => match stands_on.or(stood) {
            Some((on, held)) if on == *newest => held,
            _ => *before,
        },
        _ => Seq::NONE,
    };
    Ok(Found { journal, begins, read, tail: (tail, chain), commits, checkpoints, before })
}

/// What the journal's records say of its checkpoints, folded one record at a time as a reading reaches it: each commit
/// read, the checkpoints whose commit's record was read but for those a session passed over, and what the last
/// epoch's session stood on. [`found`] says the same from the whole of a reading, and is its definition, held equal
/// to it in a build with checks: an open that writes nothing keeps it and folds only what was appended since (D2b),
/// where `found` reads the journal again from the oldest segment kept.
#[derive(Clone, Default, Debug)]
struct Folded {
    /// Each commit read, and where its record ends.
    commits: BTreeMap<Seq, Place>,
    checkpoints: Vec<(Seq, Kind)>,
    stood: Option<(Seq, Seq)>,
    /// The newest commit a record read names durable: what lies to its record's end was synced when that record was
    /// appended, so no crash or write-back since has taken it.
    durable: Seq,
}

impl Folded {
    /// Fold a record of `kind` that ends at `end`, appended when `durable` was. A checkpoint's record comes after its
    /// commit's, which it is taken of once durable.
    fn fold(&mut self, kind: Kind, durable: Seq, end: Place) {
        self.durable = self.durable.max(durable);
        match kind {
            Kind::Commit { seq, .. } => {
                self.commits.insert(seq, end);
            }
            Kind::Epoch { stands_on, before } => {
                self.checkpoints.retain(|(seq, _)| *seq <= stands_on);
                self.stood = Some((stands_on, before));
            }
            Kind::Checkpoint { seq, .. } if self.commits.contains_key(&seq) => {
                self.checkpoints.retain(|(other, _)| *other != seq);
                self.checkpoints.push((seq, kind));
                self.stood = self.stood.filter(|(on, _)| *on != seq);
            }
            _ => {}
        }
    }

    /// Where the bytes a record read vouches were synced end: past the newest commit one names durable, if it was read.
    fn vouched(&self) -> Option<Place> {
        self.commits.get(&self.durable).copied()
    }

    /// The newest checkpoint and what is held before it, as [`found`] says them with no lock file to say what a
    /// session stands on.
    fn newest(&self) -> (Seq, Seq) {
        match self.checkpoints.iter().max_by_key(|(seq, _)| *seq) {
            Some((newest, Kind::Checkpoint { before, .. })) => match self.stood {
                Some((on, held)) if on == *newest => (*newest, held),
                _ => (*newest, *before),
            },
            _ => (Seq::NONE, Seq::NONE),
        }
    }
}

/// A transaction's operations cut into records, each as many whole operations as a commit record holds, in order:
/// where each record's operations end. Every record but the last is a part and the last is the commit, and a part
/// holds at least as much as a commit, so each fits. Nothing, if one operation alone is more than a record holds:
/// an operation is never cut between two (`format::journal`).
fn cut(ops: &[Op<'_>]) -> Option<Vec<usize>> {
    let room = Record::OPS;
    let mut ends = Vec::new();
    let mut used = 0;
    for (at, op) in ops.iter().enumerate() {
        let bytes = op.bytes();
        if bytes > room {
            return None;
        }
        if used + bytes > room {
            ends.push(at);
            used = 0;
        }
        used += bytes;
    }
    ends.push(ops.len());
    Some(ends)
}

/// What recovery read and replayed: the journal at its tail, the tree, and what the lock file is to say of them.
struct Replayed<S: System> {
    journal: Journal<S::File>,
    tree: Db<S::File>,
    /// The writer's words, of the commit replay came to.
    words: Words,
    /// What is published durable: the later of the checkpoint's commit and the number the last record carries.
    durable: Seq,
    /// Where its record ends.
    durable_at: Place,
    /// The newest checkpoint and the one before it, and where their commits' records end.
    checkpoints: (Seq, Seq),
    places: (Place, Place),
    /// One more than any epoch the journal holds.
    epoch: u32,
}

/// What opening makes of a system: the lock file, the journal and the tree, and the session's epoch.
type Parts<S> = (LockFile<<S as System>::Shared>, Journal<<S as System>::File>, Db<<S as System>::File>, u32, Seq);

/// The checkpoint whose tree is held: the one before the newest, which a recovery whose newest does not verify
/// starts from. With no checkpoint before the newest, the newest itself, which becomes the one before when the next
/// is taken, and by then the journal is trimmed up to its commit: so it is kept from when it is taken. With no
/// checkpoint at all, none, since a recovery then replays from the empty database, which reads no page.
fn held_checkpoint((newest, previous): (Seq, Seq)) -> Option<Seq> {
    [previous, newest].into_iter().find(|seq| *seq != Seq::NONE)
}

/// The most bytes of a staged value read back at once to be hashed as it is sealed.
const SEALED_PIECE: u64 = 1 << 20;

/// How long a process that tries the sync lock and finds it held sleeps at most before it looks again, in milliseconds
/// of the system's clock. A holder wakes it as it lets the lock go; this is for one that died, which the system lets go
/// of and nobody wakes for.
const LOOK: u64 = 100;

/// How long a process goes on finding the sync lock held, with the durable number unmoved, before it gives up on the
/// lock and not on durability (design.md, Group sync: a holder that makes no progress is passed): ten of its sleeps'
/// bounds, in milliseconds of the system's clock.
const GIVE_UP: u64 = 10 * LOOK;

/// An extent leased to this process: given to nothing else until the lease ends, whatever a commit says of it.
#[derive(Debug)]
pub struct Lease {
    entry: usize,
    first: PageNumber,
    pages: u64,
}

impl Lease {
    /// Its first page.
    #[must_use]
    pub fn first(&self) -> PageNumber {
        self.first
    }

    /// How many pages it is.
    #[must_use]
    pub fn pages(&self) -> u64 {
        self.pages
    }
}

/// The fewest pages a tree built aside leases at once. Each lease after its first is at least as many pages as it has
/// filled, so a load leases a few times as often as it doubles and holds back no more than it has filled.
const LOAD_PAGES: u64 = 16;

/// A tree being built aside ([`Hold::begin_load`]): its rows given in order, written into extents leased to this
/// process as they fill, and planted by a write once the last is given ([`Hold::loaded`]).
#[derive(Debug)]
pub struct Loading {
    load: tree::Load,
    /// What it was given, in the order it was given them. Each is as many pages as it asked for when it had no room, at
    /// least, so it fills some of each.
    leases: Vec<Lease>,
}

impl Loading {
    /// The leases it has, each to be ended if it is let go unplanted, as any lease is: a commit that plants it ends
    /// them.
    #[must_use]
    pub fn into_leases(self) -> Vec<Lease> {
        self.leases
    }
}

/// One process's hold on a database for writing: its system, the lock file, its journal and its tree.
pub struct Hold<S: System> {
    system: S,
    /// The lock file's words, mapped once: this hold's readers share them, so a snapshot maps none
    /// (`cost.snapshot-opens-nothing`).
    lock: Rc<LockFile<S::Shared>>,
    journal: Journal<S::File>,
    tree: Db<S::File>,
    /// The session's epoch, whose numbers this process's commits take.
    epoch: u32,
    /// How long a reader's snapshot is held from when it was taken, or a slot's from when a writer gave it, in the
    /// system's milliseconds; after that a writer of this process that looks marks it expired.
    lease: u64,
    /// How many blocks of reader slots this process has made.
    blocks: u32,
    /// What this process's writer has of its own blocks of reader slots, in order: as many as it has made, once it
    /// has looked or read since it made them. A reader shares the block its slot is in, so a snapshot after the
    /// first that uses a block maps nothing (`cost.snapshot-opens-nothing`). They are the process's own file's,
    /// which it holds its own lock on for as long as this hold is: a recovery it lives through leaves them.
    own: Vec<Rc<S::Shared>>,
    /// What this process's writer last listed of the others' blocks of reader slots, and the membership word as it
    /// loaded it before the listing: while the word stands, the blocks there are (`readers::list`).
    listed: Option<(u64, Vec<S::Shared>)>,
    /// How many segments behind its tail the journal is kept for the feed's consumers, at most, where one is set:
    /// otherwise [`FEED_CAP`]'s bytes of them.
    feed_cap: Option<u64>,
    /// The newest commit a page of which may have been written before this process opened its descriptor of the data
    /// file: what a failed write-back of may not be told to it. It vouches for the pages of later ones.
    opened_after: Seq,
    /// The oldest commit a reader held when this process last looked, as it last began a write.
    oldest_reader: Option<Seq>,
    /// The generation this process attached under. Once the lock file's has moved, a recovery has run with this
    /// process attached, and it is expired: it neither reads nor writes, and attaches again.
    attached: u64,
    /// The commit this process's open came back to, if its recovery found a write cut short past the journal's tail.
    restored: Option<Seq>,
    /// The store this hold's readers share, and the attachment it was opened under: opened by the first read of
    /// an attachment, and again by the first after the process attaches again, so that a reader of the attachment
    /// before reads its own and sets nothing in this one.
    reading: Option<(u64, Rc<Store<S::File>>)>,
    /// The tree the last of this hold's readers to end left, for the next to begin with ([`Left`]). A reader has it
    /// while it reads, so of two at once the second begins with none.
    left: Rc<RefCell<Option<Left<S::File>>>>,
    /// The write that is open, if one is: its number, and where its transaction begins in the journal. One begun by
    /// [`Hold::begin`] is open across calls, with the writer lock held.
    open: Option<Open>,
    /// How many times this process gave up on the sync lock and did without it what it would have done under it.
    passed: u64,
    /// How many records that vouch it has appended: [`Hold::vouched`].
    vouched: u64,
    /// The count of takes of the writer lock as this process's last take left it, let go of as a living process lets
    /// go: none if it has not taken it, or if that take unwound or its write was abandoned (W11).
    takes_left: Option<u64>,
    /// The count as this take left it, while it holds the lock: what [`Hold::takes_left`] becomes when it lets go.
    takes_took: Option<u64>,
    /// How many times it waited behind another's vouch: [`Hold::vouched_waits`].
    vouched_waits: u64,
    /// Of its looks to vouch, those that found a record wanted, and their tries of the writer lock, taken and
    /// refused: [`Hold::vouch_looks`].
    vouch_looks: [u64; 3],
    /// When, in the request this process is making (a sync, a checkpoint, a write's beginning, a recovery or a
    /// close), it first found the sync lock held, and the durable number then: carried from one try of the lock to the
    /// next until it takes the lock or finds its commit durable, so that one that gave up and must append again does
    /// not wait the bound a second time behind the same holder, holding the writer lock. None as a request begins.
    refused: Option<(u64, Seq)>,
}

/// What a try of the sync lock came to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SyncLock {
    /// It is held.
    Held,
    /// It is not held, and the durable number has come to what was enough.
    Enough,
    /// It is not held, and was given up on: its holder was passed (design.md, Group sync), and what would have been
    /// done under it is done without it.
    Passed,
}

/// A write that is open: the number it commits as, and where its transaction begins in the journal, what it appends
/// being given up from there if it does not commit.
#[derive(Clone, Copy, Debug)]
struct Open {
    seq: Seq,
    began: (Place, Option<Hash128>),
}

/// How many bytes of journal behind its tail's segment are kept for the feed's consumers unless a cap is set:
/// 64 MiB, of the segments as long as each is ([`Journal::back`]), 4 of the door's (W22) and 63 of the least.
pub const FEED_CAP: u64 = 64 << 20;

/// The least that forces a checkpoint, in bytes of journal or of pages waiting for one: v1's 16 MiB.
pub const BACKPRESSURE: u64 = 16 << 20;

/// How long a reader's lease is unless it is set: thirty seconds.
pub const LEASE: u64 = 30_000;

/// The fewest free pages that a checkpoint gives back to the system, as a hole or by cutting the file short: fewer are
/// left to be used again, since what is cut off a file that is growing is grown again.
pub const GIVES_BACK: u64 = 256;

impl<S: System> fmt::Debug for Hold<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hold").field("journal", &self.journal).field("epoch", &self.epoch).finish_non_exhaustive()
    }
}

impl<S: System> Hold<S> {
    /// Make a database: its data file, its journal's first segment, and its lock file laid out with nothing
    /// committed.
    ///
    /// # Errors
    ///
    /// What the system and the tree refuse.
    pub fn make(mut system: S, page_size: u32, database: Database, segment: u64, epoch: u32) -> Result<Hold<S>, Error> {
        // Made under the recovery lock, and its own lock taken before that is let go, as an opener's is.
        system.lock(Lock::Recovery, How::Exclusive, true)?;
        let made = Self::made(&mut system, page_size, database, segment, epoch);
        let own = made.is_ok().then(|| system.lock(Lock::Own, How::Exclusive, true));
        let _ = system.unlock(Lock::Recovery);
        let (lock, journal, tree, epoch, opened_after) = made?;
        own.transpose()?;
        let attached = lock.generation().number;
        let mut hold = Hold {
            system,
            lock: Rc::new(lock),
            journal,
            tree,
            epoch,
            lease: LEASE,
            blocks: 0,
            own: Vec::new(),
            listed: None,
            feed_cap: None,
            oldest_reader: None,
            opened_after,
            attached,
            restored: None,
            reading: None,
            left: Rc::new(RefCell::new(None)),
            open: None,
            passed: 0,
            vouched: 0,
            takes_left: None,
            takes_took: None,
            vouched_waits: 0,
            vouch_looks: [0; 3],
            refused: None,
        };
        hold.begin_epoch(epoch, None)?;
        Ok(hold)
    }

    /// The files of a new database, and its lock file laid out with nothing committed.
    fn made(system: &mut S, page_size: u32, database: Database, segment: u64, epoch: u32) -> Result<Parts<S>, Error> {
        // The journal first, synced with the directory, and the data file's header last: a database is made once
        // its data file has a header, and a maker that dies before that leaves a file of zeros or none, which the
        // next maker writes over, with a segment it makes again. Nothing is committed before the header is on the
        // medium, since the epoch commit comes after this returns.
        // Under the recovery lock, so a second maker waits; and nothing is touched if a maker before has finished.
        match Db::open(system.data()?) {
            Ok(_) => return Err(Error::Tree(tree::Error::Store(store::Error::NotEmpty))),
            Err(tree::Error::Store(store::Error::NotYetMade)) => {}
            // Something is there, of another version or damaged: it is not made over.
            Err(refused) => return Err(refused.into()),
        }
        // Nothing is written into a journal before its data file has a header.
        if let Some(number) = Journal::used(system)? {
            return Err(Error::Journal(journal::Error::Used(number)));
        }
        let journal = Journal::make(system, database, segment)?;
        let mut tree = Db::create(system.data()?, page_size, database)?;
        tree.store_mut().sync().map_err(tree::Error::from)?;
        system.sync_directory()?;
        let lock = LockFile::new(system.shared(LockFile::<S::Shared>::WORDS)?);
        lock.lay_out(database);
        let none = Words {
            committed: Seq::NONE,
            tail: Place::head(0),
            chain: None,
            catalog: None,
            content: [0; 16],
            space: None,
        };
        lock.write_words(0, &none);
        // The file is this process's own making.
        Ok((lock, journal, tree, epoch, Seq::NONE))
    }

    /// Begin the session's epoch: its epoch record, appended and synced before anything is committed in it, and
    /// then its epoch commit, which says where the epoch before it in the history ended, if one did, and puts that
    /// into the epochs tree. A recovery begins a new epoch so (K6, K8); a new database begins the first.
    ///
    /// # Errors
    ///
    /// What the system and the journal refuse, and what [`Hold::transact`] answers.
    pub fn begin_epoch(&mut self, epoch: u32, ended: Option<(u32, u32)>) -> Result<Seq, Error> {
        self.locked(|hold| hold.epoch_begun(epoch, ended))
    }

    /// Under the writer lock, before a write: begin the epoch the lock file says is pending, or the one it says
    /// is begun whose epoch commit is not the newest commit's epoch, because its writer died between its record
    /// and its commit. The epoch before it ended where the newest commit is. Say the copy in use after.
    fn begun(&mut self, copy: Words) -> Result<Words, Error> {
        let committed = copy.committed;
        let epoch = match self.lock.pending_epoch() {
            Some(epoch) => epoch,
            None if committed.epoch() < self.epoch => self.epoch,
            // The session's epoch has no place left: the next begins where it stands (design.md, Sessions and
            // epochs). Every epoch the journal holds is this one or before it.
            None if committed.next().is_none() => self.epoch + 1,
            None => return Ok(copy),
        };
        let ended = (committed != Seq::NONE).then(|| (committed.epoch(), committed.place()));
        self.epoch_begun(epoch, ended)?;
        let copy = self.lock.words(self.lock.state().in_use);
        // The epoch's commit was one, and the write's is another.
        self.look(copy.committed)?;
        Ok(copy)
    }

    /// Under the writer lock: the epoch record, made durable with every record before it, and the epoch commit,
    /// with nothing between them, so that the epoch commit is the epoch's first commit whoever else is writing.
    fn epoch_begun(&mut self, epoch: u32, ended: Option<(u32, u32)>) -> Result<Seq, Error> {
        self.refused = None;
        let copy = self.ready()?;
        self.epoch_begun_from(copy, epoch, ended)
    }

    /// [`Hold::epoch_begun`] from the copy in use, which the caller has made ready: a recovery with processes
    /// attached, which the poison flag covers, does so itself.
    fn epoch_begun_from(&mut self, copy: Words, epoch: u32, ended: Option<(u32, u32)>) -> Result<Seq, Error> {
        let hold = self;
        // The record is on the medium only once every record before it is, since a reading stops at the first that
        // is not: what this process cannot vouch for it appends again first, as a sync does.
        let (durable, from) = (hold.lock.durable(), hold.lock.durable_at());
        if !hold.journal.vouches(from.segment, copy.tail.segment, durable)
            && let Err(refused) = hold.journal.append_again(&mut hold.system, from, copy.tail, durable)
        {
            hold.lock.poison();
            return Err(refused.into());
        }
        // What lies past where an open looked may be what a write cut short left, in the tail's segment or past a
        // seal in the next, and the session's records would reach it: zeroed before the record, whose sync puts on
        // the medium the zeros of its own segment. Those of a later one go with that one's sync.
        let tail = hold.journal.tail();
        let _ = hold.journal.zero_past(&mut hold.system, tail);
        hold.lock.begin();
        let (stands_on, before) = hold.lock.checkpoints();
        let starts = Kind::Epoch { stands_on, before };
        if let Err(refused) = hold.journal.append(&mut hold.system, starts, epoch, durable, &[]) {
            hold.lock.poison();
            return Err(refused.into());
        }
        let tail = hold.journal.tail();
        // A sync of the journal, under the sync lock as every one is (design.md, Group sync), taken under the writer lock.
        let synced = hold
            .under_the_sync_lock(|hold| Ok(hold.journal.sync_through(&mut hold.system, from.segment, tail.segment)))?;
        if synced.is_err() {
            hold.lock.poison();
            return Err(Error::Poisoned);
        }
        // The tail is past the epoch record, which numbers nothing: the copy in use is as it was but for that.
        let words = Words { tail: hold.journal.tail(), chain: hold.journal.chain(), ..copy };
        hold.lock.write_words(1 - hold.lock.state().in_use, &words);
        hold.lock.switch();
        hold.lock.store_carried(durable);
        hold.lock.store_epoch(epoch, false);
        hold.epoch = epoch;
        let seq = Seq::new(epoch, 1);
        let began = (hold.journal.tail(), hold.journal.chain());
        let written = match hold.tree.begin_as(seq) {
            Ok(()) => {
                let ran = ended.map_or(Ok(()), |(epoch, place)| hold.tree.ended(epoch, place));
                hold.write(seq, began, ran)
            }
            Err(refused) => Err(refused.into()),
        };
        match written {
            Ok(()) => Ok(seq),
            Err(Error::Unknown) => Err(Error::Unknown),
            Err(refused) => {
                hold.lock.clear();
                Err(refused)
            }
        }
    }

    /// Whether the commit of `held` is durable: within the session's epoch, once the durable number is not before
    /// it; of an earlier epoch, by where its epoch ended, believed once the epoch commit that says so is durable, and
    /// lost if no end of it is believed and a later epoch's commit is durable, which an epoch's end would be before.
    /// A number of another epoch is never compared with the durable number. [`Seq::NONE`] is before every commit and
    /// of no epoch, and is durable whatever the session.
    ///
    /// The session's epoch is the lock file's, read without the lock. It catches up, under the writer lock, only to
    /// answer a number of an epoch before that one, by the epochs tree; and not under this thread's own write held
    /// open, which holds the lock and follows the newest commit already. A number of the session's epoch, or after,
    /// is answered without the lock, so a write held open elsewhere does not hold it off. Either way the durable
    /// number, which a sync raises without the lock, is read last, and believed only if the session has neither
    /// failed nor been recovered since the epoch was read: one recovered between would have it of an epoch this
    /// process does not know, and a number the recovery lost is before it (`epochs.rs`).
    ///
    /// # Errors
    ///
    /// As [`Hold::catch_up`]; [`Error::Poisoned`] or [`Error::Expired`] if the session failed or was recovered as
    /// it was asked; and what reading the epochs tree can answer.
    pub fn durable(&mut self, held: Seq) -> Result<Durability, Error> {
        // Before every commit, and of no epoch: the first epoch is 1.
        if held == Seq::NONE {
            return Ok(Durability::Durable);
        }
        let epoch = self.lock.session_epoch().unwrap_or(self.epoch);
        if self.open.is_none() && held.epoch() < epoch {
            self.catch_up()?;
        }
        let durable = self.lock.durable();
        self.in_session()?;
        if held.epoch() >= epoch {
            return Ok(if held <= durable { Durability::Durable } else { Durability::NotYet });
        }
        let ends: Vec<(u32, u32, u32)> =
            self.tree.ends(At::Newest)?.into_iter().filter(|(_, _, by)| Seq::new(*by, 1) <= durable).collect();
        let believed: Vec<(u32, u32)> = ends.iter().map(|(epoch, place, _)| (*epoch, *place)).collect();
        let believed_by: Vec<u32> = ends.iter().map(|(_, _, by)| *by).collect();
        if let Some((_, end)) = believed.iter().find(|(epoch, _)| *epoch == held.epoch()) {
            return Ok(if held.place() <= *end { Durability::Durable } else { Durability::Lost });
        }
        // A believed epoch commit of a later epoch that says nothing of this one: each says where the epoch before
        // it in the history ended, so this one did not reach the history, and no later one will say otherwise.
        if believed_by.iter().any(|by| *by > held.epoch()) {
            return Ok(Durability::Lost);
        }
        // The newest commit is of a later epoch whose epoch commit is durable, and the history to it has no end of this
        // one believed. That commit may say where no epoch ended, having begun after a history lost whole, and this
        // epoch is not in the history either way. It leans on the epochs tree holding every end the history has: an
        // end is only ever added. The door refuses a tree whose name begins with a zero byte to every write, so a
        // restore or a reset, a drop and a plant of each of the caller's trees, carries the ends over and is no new
        // history; nothing swaps the catalog whole; the vacuum moves pages and not rows; and an epoch is ended again
        // only after the commit that ended it first was lost, its row with it.
        let newest = self.tree.seq(At::Newest)?;
        if newest.epoch() > held.epoch() && Seq::new(newest.epoch(), 1) <= durable {
            return Ok(Durability::Lost);
        }
        Ok(Durability::NotYet)
    }

    /// Open a database that is there: recover it if nobody has it open, join the session if someone does.
    ///
    /// Under the recovery lock, every other process's own lock is tried, shared and without waiting: one refused
    /// is a process that is there, and one given is of a process that is gone, which is forgotten. An opener that
    /// finds nobody recovers; one that finds anybody joins. Either then takes its own lock, last, and only then
    /// lets the recovery lock go (design.md, Opening).
    ///
    /// # Errors
    ///
    /// [`Error::NoCheckpoint`] if a recovery finds no checkpoint to start from; [`Error::Replayed`] if a record
    /// replayed is not what it says; what [`Hold::join`] answers; and what the system refuses.
    pub fn open(mut system: S, database: Database, segment: u64) -> Result<Hold<S>, Error> {
        system.lock(Lock::Recovery, How::Exclusive, true)?;
        let parts =
            Self::syncs_as_made(&mut system).and_then(|()| Self::anybody(&mut system, database)).and_then(|anybody| {
                match anybody {
                    true => Self::joined(&mut system, database, segment, 1).map(|parts| (parts, None)),
                    false => Self::recovered(&mut system, database, segment),
                }
            });
        let ((lock, journal, tree, epoch, opened_after), restored) = match parts {
            Ok(parts) => parts,
            Err(refused) => {
                let _ = system.unlock(Lock::Recovery);
                return Err(refused);
            }
        };
        // Its own lock last, and only then the recovery lock let go.
        let own = system.lock(Lock::Own, How::Exclusive, true);
        let unlocked = system.unlock(Lock::Recovery);
        own?;
        unlocked?;
        let attached = lock.generation().number;
        let mut hold = Hold {
            system,
            lock: Rc::new(lock),
            journal,
            tree,
            epoch,
            lease: LEASE,
            blocks: 0,
            own: Vec::new(),
            listed: None,
            feed_cap: None,
            oldest_reader: None,
            opened_after,
            attached,
            restored,
            reading: None,
            left: Rc::new(RefCell::new(None)),
            open: None,
            passed: 0,
            vouched: 0,
            takes_left: None,
            takes_took: None,
            vouched_waits: 0,
            vouch_looks: [0; 3],
            refused: None,
        };
        // Joined a session whose sync has failed: the processes are there, and this one recovers it with them. If
        // another does as it waits, it joins the session as it is then, which may have failed again.
        loop {
            match hold.in_session() {
                Ok(()) => return Ok(hold),
                Err(Error::Expired) => {
                    let generation = hold.lock.generation().number;
                    let lock;
                    (lock, hold.journal, hold.tree, hold.epoch, hold.opened_after) =
                        Self::joined(&mut hold.system, database, segment, 1)?;
                    hold.lock = Rc::new(lock);
                    hold.attached = generation;
                    hold.listed = None;
                }
                // Recovered by this process, or by another as it waited: which is asked again.
                Err(_) => match hold.recover() {
                    Ok(_) | Err(Error::Expired) => {}
                    Err(refused) => return Err(refused),
                },
            }
        }
    }

    /// Whether the system syncs as the one the database was made by did, asked before anything else of the database
    /// is read or written: a database made by a system that does not sync, design.md's `test_no_sync`, is opened only
    /// by one that does not, and the other way ([`store::Error::TestNoSync`]).
    fn syncs_as_made(system: &mut S) -> Result<(), Error> {
        Ok(store::Store::syncs_as_made(&system.data()?).map_err(tree::Error::Store)?)
    }

    /// Whether any other process has the database open: one whose own lock, tried shared and without waiting, is
    /// refused. One whose lock is given is gone, and its file is tidied away.
    ///
    /// A file tidied away is added for in the membership word, if the memory is laid out: a writer that kept the gone
    /// process's blocks lists again, and keeps them no more, so a kept slot in them holds nothing back from then.
    /// Added for at once, and not by this process's attach, which an open that fails after this does not reach.
    fn anybody(system: &mut S, database: Database) -> Result<bool, Error> {
        let lock = LockFile::new(system.shared(LockFile::<S::Shared>::WORDS)?);
        let mut anybody = false;
        for other in system.others()? {
            if system.lock(Lock::Of(other), How::Shared, false)? {
                // Its file is deleted while its lock is held, as the system asks, and the lock let go after.
                system.forget(other)?;
                if lock.is_laid_out_for(database) {
                    lock.join_members();
                }
                system.unlock(Lock::Of(other))?;
            } else {
                anybody = true;
            }
        }
        Ok(anybody)
    }

    /// Join a database whose lock file is laid out and whose session is live.
    ///
    /// # Errors
    ///
    /// [`Error::NotLaidOut`], and what the system, the tree and the journal refuse.
    pub fn join(mut system: S, database: Database, segment: u64, epoch: u32) -> Result<Hold<S>, Error> {
        Self::syncs_as_made(&mut system)?;
        let (lock, journal, tree, epoch, opened_after) = Self::joined(&mut system, database, segment, epoch)?;
        system.lock(Lock::Own, How::Exclusive, true)?;
        let attached = lock.generation().number;
        Ok(Hold {
            system,
            lock: Rc::new(lock),
            journal,
            tree,
            epoch,
            lease: LEASE,
            blocks: 0,
            own: Vec::new(),
            listed: None,
            feed_cap: None,
            oldest_reader: None,
            opened_after,
            attached,
            restored: None,
            reading: None,
            left: Rc::new(RefCell::new(None)),
            open: None,
            passed: 0,
            vouched: 0,
            takes_left: None,
            takes_took: None,
            vouched_waits: 0,
            vouch_looks: [0; 3],
            refused: None,
        })
    }

    /// What a process that joins has: the lock file, the journal and the tree, and the session's epoch.
    fn joined(system: &mut S, database: Database, segment: u64, epoch: u32) -> Result<Parts<S>, Error> {
        let lock = LockFile::new(system.shared(LockFile::<S::Shared>::WORDS)?);
        if !lock.is_laid_out_for(database) {
            return Err(Error::NotLaidOut);
        }
        let tree = Db::open(system.data()?)?;
        let mut journal = Journal::open(system, database, segment)?;
        // Outside the writer lock a record of the commit after the committed number may be written already.
        journal.since(lock.committed().next().unwrap_or(lock.committed()));
        // Loaded after the descriptor is opened: what was newest as it was is no newer. And the commit that may have
        // been in the middle of being made: the next, or the first of an epoch that is being begun.
        let committed = lock.committed();
        let next = committed.next().unwrap_or(Seq::new(committed.epoch() + 1, 1));
        let begins = lock.epoch().map(|(epoch, _)| epoch).or_else(|| lock.pending_epoch()).unwrap_or(epoch);
        let opened_after = if begins > committed.epoch() { next.max(Seq::new(begins, 1)) } else { next };
        Ok((lock, journal, tree, epoch, opened_after))
    }

    /// Recover a database nobody has open, under the recovery lock (design.md, Recovery). It syncs nothing.
    ///
    /// 1. Read the journal from the head of its newest run, through each seal, to the first record that is not
    ///    whole or does not follow the one before.
    /// 2. Take the newest checkpoint it records whose commit's record was read and whose tree verifies: every page
    ///    stamped since the checkpoint before it, against what its parent says. If it does not, the one before it:
    ///    the empty database if there is none, which the journal is kept whole for. If neither does, the database
    ///    is refused. Checkpoints are tried by their commits' order, not by where their records are.
    /// 3. Replay every commit after it, in order, through the write path, held to the content hash each record
    ///    carries.
    /// 4. Lay the lock file out with the commit replay came to. What is published durable is the checkpoint's
    ///    commit, or the durable number the last record read carries if that is later. The checkpoint before the
    ///    newest the journal records is held, which after a fall back is the one recovery started from. The
    ///    epoch is pending, one more than any the journal holds, for the session's first write to begin.
    /// 5. If anything but zeros lies within a record's most past where reading stopped, a write was cut short there:
    ///    say the commit replay came to, and zero the journal past that place, the rest of its segment and every
    ///    segment after it, so that the next open finds it again only if another crash cuts another write short.
    ///    The zeros are not synced: they reach the medium with the segment's next sync, or as the process closes.
    ///    A read past where reading stopped that the system refuses says nothing, as a trace that is not there does:
    ///    the open goes by evidence, and replay has read what it needs; and a zeroing it refuses is let go likewise.
    fn recovered(system: &mut S, database: Database, segment: u64) -> Result<(Parts<S>, Option<Seq>), Error> {
        let Replayed { mut journal, tree, words, durable, durable_at, checkpoints, places, epoch } =
            Self::replayed(system, database, segment, None, &[])?;
        let restored = journal.cut_past(system, words.tail).unwrap_or(false).then_some(words.committed);
        if restored.is_some() {
            // Zeroed as well as the system lets: what it refuses, the session's first write zeros again.
            let _ = journal.zero_past(system, words.tail);
        }
        let lock = LockFile::new(system.shared(LockFile::<S::Shared>::WORDS)?);
        lock.lay_out(database);
        lock.write_words(0, &words);
        lock.store_root(words.catalog.map(|(child, height)| (child.page, height)));
        lock.store_committed(words.committed);
        lock.store_durable(durable);
        lock.store_durable_at(durable_at);
        // The durable number published is what the last record read carries.
        lock.store_carried(durable);
        lock.store_checkpoints(checkpoints.0, checkpoints.1);
        lock.store_checkpoint_places(places.0, places.1);
        lock.store_pending_epoch(epoch);
        lock.recovered(lock.generation());
        // Every record read was written before this process opened the journal.
        journal.since(words.committed);
        // What is stamped since the newest checkpoint this process wrote, replaying.
        Ok(((lock, journal, tree, epoch, Seq::NONE), restored))
    }

    /// Recover the session after a failed sync, with every process still attached (design.md, Recovery because of
    /// the flag), and say the new epoch's commit. Under the recovery lock and the writer lock, with the flag kept
    /// set throughout so that nothing is read or committed:
    ///
    /// 1. Read the journal, take the checkpoint the session stands on or the one before, and replay after it.
    /// 2. Publish what replay came to in place: the copy not in use, the switch, the root word, the committed
    ///    number and the checkpoints. The lock file is not laid out again, since its generation is never set back.
    /// 3. Append the stretch after the durable number again, so that the system has what it may have given up on
    ///    to write once more; what it gave up on and has since evicted ended the reading, and is gone.
    /// 4. Begin a new epoch: its record, synced, and its epoch commit, saying where the epoch before ended, synced
    ///    and published durable, since the processes attached hold numbers it answers.
    /// 5. Raise the generation and clear the flag, in one store. Every other process is now expired.
    ///
    /// A recovery that dies part-way leaves the flag set, and the next process to act finishes it. With the flag
    /// not set there is nothing to recover: this process is expired if the generation has moved, and otherwise
    /// says the committed number.
    ///
    /// # Errors
    ///
    /// [`Error::Expired`] as above, [`Error::Poisoned`] if a sync fails, and what reading and replaying refuse. The
    /// flag is then still set.
    pub fn recover(&mut self) -> Result<Seq, Error> {
        self.system.lock(Lock::Recovery, How::Exclusive, true)?;
        let recovered = self.locked(Self::recovered_attached);
        let unlocked = self.system.unlock(Lock::Recovery);
        let seq = recovered?;
        unlocked?;
        Ok(seq)
    }

    fn recovered_attached(&mut self) -> Result<Seq, Error> {
        self.refused = None;
        let generation = self.lock.generation();
        if !generation.poisoned {
            return match generation.number == self.attached {
                true => Ok(self.lock.committed()),
                false => Err(Error::Expired),
            };
        }
        let stands_on = self.lock.checkpoints();
        // The processes are there, and one that is filling goes on: its extent is spared. One that is gone is not.
        self.end_the_gone_s_leases()?;
        let leased: Vec<Extent> = self.lock.leases().map(|(_, _, extent)| extent).collect();
        let (database, size) = (self.journal.database(), self.journal.size());
        let Replayed { journal, tree, words, checkpoints, places, epoch, .. } =
            Self::replayed(&mut self.system, database, size, Some(stands_on), &leased)?;
        (self.journal, self.tree, self.opened_after) = (journal, tree, Seq::NONE);
        let lock = &self.lock;
        lock.write_words(1 - lock.state().in_use, &words);
        lock.switch();
        lock.store_root(words.catalog.map(|(child, height)| (child.page, height)));
        lock.store_committed(words.committed);
        lock.store_checkpoints(checkpoints.0, checkpoints.1);
        lock.store_checkpoint_places(places.0, places.1);
        lock.clear();
        // Every record read was written before this process read it, by processes whose syncs are not believed.
        self.journal.since(words.committed);
        let (durable, from) = (self.lock.durable(), self.lock.durable_at());
        self.journal.append_again(&mut self.system, from, words.tail, durable)?;
        let committed = words.committed;
        let ended = (committed != Seq::NONE).then(|| (committed.epoch(), committed.place()));
        let copy = self.lock.words(self.lock.state().in_use);
        let seq = self.epoch_begun_from(copy, epoch, ended)?;
        let tail = self.journal.tail();
        let synced = self
            .under_the_sync_lock(|hold| Ok(hold.journal.sync_through(&mut hold.system, from.segment, tail.segment)))?;
        if synced.is_err() {
            return Err(Error::Poisoned);
        }
        if self.lock.raise_durable(seq) == seq {
            self.lock.store_durable_at(tail);
        }
        self.lock.recovered(generation);
        self.attached = generation.number + 1;
        self.listed = None;
        Ok(seq)
    }

    /// Steps 1 to 3 of recovery: read the journal, take a checkpoint, and replay every commit after it. A recovery
    /// with processes attached takes none newer than `stands_on`, the one the session stands on (design.md,
    /// Recovery because of the flag). Say what the lock file is to hold.
    fn replayed(
        system: &mut S,
        database: Database,
        segment: u64,
        stands_on: Option<(Seq, Seq)>,
        leased: &[Extent],
    ) -> Result<Replayed<S>, Error> {
        let Found { mut journal, begins, read, tail: (tail, chain), commits, checkpoints, before, .. } =
            found(system, database, segment, stands_on)?;
        let ends = |seq: Seq| commits.iter().find(|(at, _)| *at == seq).map(|(_, end)| *end);
        journal.at(tail, chain);
        // Each, newest first, and then the empty database if the journal is whole. One whose process died before it
        // published it counts, and may be held by nothing: so all but the newest are verified whole.
        let mut taken = None;
        for (at, (seq, kind)) in checkpoints.iter().enumerate() {
            let Kind::Checkpoint { root, space, .. } = *kind else { unreachable!("it is a checkpoint's record") };
            let since = if at == 0 { before } else { Seq::NONE };
            let mut tree = Db::open(system.data()?)?;
            if tree.follow(*seq, root, space).is_ok() && tree.verify(since).is_ok() {
                taken = Some((tree, *seq));
                break;
            }
        }
        let (mut tree, from) = match taken {
            Some(taken) => taken,
            // Nothing in the file is anybody's: it is all given out again.
            None if begins == Place::head(0) => {
                let mut tree = Db::open(system.data()?)?;
                tree.abandon();
                tree.follow(Seq::NONE, None, None)?;
                (tree, Seq::NONE)
            }
            None => return Err(Error::NoCheckpoint),
        };
        // Pages are reusable up to the checkpoint before the newest. One that did not verify is neither: what is fallen
        // back to stands alone.
        let previous = if checkpoints.first().is_some_and(|(newest, _)| *newest == from) { before } else { Seq::NONE };
        tree.hold_back(held_checkpoint((from, previous)));
        // A commit replayed is given nothing a link still ahead names: an ordinary record names no pages, and its pages
        // are chosen again, where the value's bytes may lie (`staging.rs`). Each is claimed as its link is replayed.
        let size = tree.store().page_size() as u64;
        let named = read.iter().flat_map(|record| &record.ops).flat_map(|done| tree::named(done, size));
        let kept: Vec<Extent> = leased.iter().copied().chain(named).collect();
        tree.hold_out(&kept)?;
        let mut committed = from;
        // A transaction's parts, read before its commit record: its operations are theirs and then the commit's.
        let mut parts: Vec<tree::Done> = Vec::new();
        for record in &read {
            let (seq, content) = match record.kind {
                Kind::Part => {
                    parts.extend(record.ops.iter().cloned());
                    continue;
                }
                Kind::Commit { seq, content } => (seq, content),
                // A transaction's records may lie in more than one segment, with a seal between them.
                Kind::Seal { .. } => continue,
                _ => {
                    parts.clear();
                    continue;
                }
            };
            let before = core::mem::take(&mut parts);
            if seq <= from {
                continue;
            }
            tree.begin_as(seq)?;
            for done in before.iter().chain(&record.ops) {
                if let Err(refused) = tree.apply(&done.op()) {
                    tree.abort()?;
                    return Err(Error::Tree(refused));
                }
            }
            tree.commit()?;
            if tree.content(At::Newest)? != content {
                return Err(Error::Replayed { seq });
            }
            committed = seq;
        }
        let carried = read.last().map_or(Seq::NONE, |record| record.durable);
        let durable = from.max(carried);
        let root = tree.root(At::Newest)?;
        let words = Words {
            committed,
            tail,
            chain,
            catalog: root.map(|root| (root.child, root.height)),
            content: tree.content(At::Newest)?,
            space: tree.space_of(At::Newest)?,
        };
        let place = |seq: Seq| ends(seq).unwrap_or(Place::head(0));
        Ok(Replayed {
            journal,
            tree,
            words,
            durable,
            durable_at: ends(durable).unwrap_or(Place::head(0)),
            checkpoints: (from, previous),
            places: (place(from), place(previous)),
            epoch: read.iter().map(|record| record.epoch).max().unwrap_or(0) + 1,
        })
    }

    /// The tree, as this process last followed it.
    pub fn tree(&mut self) -> &mut Db<S::File> {
        &mut self.tree
    }

    /// The commit this process's open came back to, if its recovery found a write cut short past the journal's tail:
    /// nothing for an open that joined a session, or that found zeros there, as a clean close leaves (`docs/plan.md`,
    /// What an open says it restored). Evidence is all it goes by: a loss that left no trace there is not said.
    #[must_use]
    pub fn restored(&self) -> Option<Seq> {
        self.restored
    }

    /// What a clean close does, never waiting for a writer, so that the next open finds nothing to replay, or at
    /// least nothing a loss of power cut short (`docs/design.md`, Recovery): a checkpoint of the newest commit if
    /// this process `wrote` and none as new is there; else, or if it was not taken, a sync of the journal if the newest
    /// commit is not durable, which puts on the medium what it replayed of a writer that died or what one that is gone
    /// left unsynced; and a sync of what it zeroed of the journal and has not synced since. A process that is writing
    /// checkpoints in its turn, and a close that waited would hang with it. What is not taken, or fails, leaves what a
    /// close that was not clean leaves.
    pub fn close(&mut self, wrote: bool) {
        self.refused = None;
        if wrote && self.lock.committed() > self.lock.checkpoints().0 {
            let _ = self.checkpoint_unless_writing();
        }
        if self.lock.committed() > self.lock.durable() {
            let _ = self.sync_if(false, false, None);
        }
        if self.journal.has_zeros_unsynced() {
            let _ = self.under_the_sync_lock(|hold| Ok(hold.journal.sync_zeros()));
        }
    }

    /// The journal, as this process has it.
    pub fn journal(&self) -> &Journal<S::File> {
        &self.journal
    }

    /// Whether a checkpoint is due (`docs/design.md`, Backpressure): the journal since the record of the newest
    /// checkpoint's commit, or the pages that wait for a checkpoint to be given out again, past the larger of
    /// [`BACKPRESSURE`] and a quarter of the data file. Of the newest commit this process follows. What a reader
    /// holds is not counted, as of this process's last look: no checkpoint frees it, and counted it would have
    /// every write take one for as long as the reader reads.
    #[must_use]
    pub fn wants_checkpoint(&self) -> bool {
        self.wants_checkpoint_past(1)
    }

    /// Scratch, never merged: [`Hold::wants_checkpoint`] with the bound `times` as large.
    #[must_use]
    pub fn wants_checkpoint_past(&self, times: u64) -> bool {
        let tail = self.lock.words(self.lock.state().in_use).tail;
        let (from, _) = self.lock.checkpoint_places();
        let journal = self.journal.between(from, tail);
        let store = self.tree.store();
        let page = store.page_size() as u64;
        let waiting = self.tree.waiting(self.oldest_reader) * page;
        let bound = BACKPRESSURE.max(store.file().len() / 4) * times;
        journal >= bound || waiting >= bound
    }

    /// The lock file.
    pub fn lock_file(&self) -> &LockFile<S::Shared> {
        &self.lock
    }

    /// The system.
    pub fn system(&mut self) -> &mut S {
        &mut self.system
    }

    /// Each commit published after `after`, in order, and what it says it changed (`tracked::dirty`), as the
    /// journal has them: what a process that keeps watches reads to know which went stale, its own commits and every
    /// other process's alike. Nothing if the journal no longer holds every commit after `after`, its segments trimmed
    /// past them: a process that fell that far behind asks the stamps instead.
    ///
    /// It reads the journal from the head of its newest run each time it is asked, and stops at the committed
    /// number: a record past it is not published, and may yet be written over.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] and [`Error::Expired`], as a read is refused, and what reading the journal refuses.
    pub fn changes(&mut self, after: Seq) -> Result<Option<Vec<(Seq, tracked::Ranges)>>, Error> {
        let committed = self.lock.committed();
        let (database, size) = (self.journal.database(), self.journal.size());
        let mut journal = Journal::open(&mut self.system, database, size)?;
        let mut reading = journal.read();
        // A trim deletes whole segments, so the journal may begin inside a transaction whose first parts are gone:
        // the first commit read is whole only if the end of a transaction was read before it.
        let (mut changes, mut parts, mut first, mut ended) = (Vec::new(), Vec::new(), None, false);
        while let Some((_, record)) = reading.next(&mut self.system)? {
            let done: Vec<tree::Done> = record.ops().filter_map(|op| tree::Done::of(&op)).collect();
            match record.kind {
                Kind::Part => parts.extend(done),
                Kind::Seal { .. } => {}
                Kind::Commit { seq, .. } if seq <= committed => {
                    first.get_or_insert((seq, ended));
                    parts.extend(done);
                    let all = core::mem::take(&mut parts);
                    if seq > after {
                        changes.push((seq, tracked::dirty(&all)));
                    }
                }
                Kind::Commit { .. } => break,
                _ => {
                    parts.clear();
                    ended = true;
                }
            }
        }
        // Every commit after `after` is there if the first read is no later than it, or, read whole, is the one
        // after it: the next place of its epoch, or the database's first. Where that cannot be told, across the
        // end of an epoch or with the journal beginning inside the commit, it is answered as not there: the stamps
        // answer instead, which costs more and misses nothing.
        let held = match first {
            None => committed <= after,
            Some((first, _)) if first <= after => true,
            Some((first, whole)) => whole && (Some(first) == after.next() || first == Seq::new(1, 1)),
        };
        // As a read ends: what was read under a flag set, or a generation moved, is not given.
        self.in_session()?;
        Ok(held.then_some(changes))
    }

    /// Sleep until a commit after `after` is published, by any process, and say the committed number then; or
    /// until `within` milliseconds have gone by on the system's clock, and say nothing. It sleeps on the wake word,
    /// which every commit bumps after storing its number: the word is loaded before the number, so a commit
    /// published after the load of the number changes the word, and the sleep ends. A commit there is is said
    /// whatever the time: one published as the time runs out is not missed for it.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] and [`Error::Expired`], as a read is refused, and what the system refuses.
    pub fn wait_for(&mut self, after: Seq, within: u64) -> Result<Option<Seq>, Error> {
        let until = self.system.now().saturating_add(within);
        loop {
            let generation = self.lock.generation();
            if generation.poisoned {
                return Err(Error::Poisoned);
            }
            if generation.number != self.attached {
                return Err(Error::Expired);
            }
            let wake = self.lock.wake();
            let committed = self.lock.committed();
            if committed != after {
                return Ok(Some(committed));
            }
            let left = until.saturating_sub(self.system.now());
            if left == 0 {
                return Ok(None);
            }
            self.system.wait(WAKE, wake, left)?;
        }
    }

    /// Whether the session is the one this process attached under, and not to be recovered: what a read asks.
    fn in_session(&self) -> Result<(), Error> {
        let generation = self.lock.generation();
        if generation.poisoned {
            return Err(Error::Poisoned);
        }
        if generation.number != self.attached {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// Follow the newest commit, as a writer does: under the writer lock, mending first what a dead writer left.
    ///
    /// # Errors
    ///
    /// As [`Hold::transact`] before its write.
    pub fn catch_up(&mut self) -> Result<Seq, Error> {
        self.locked(|hold| {
            hold.ready()?;
            Ok(hold.tree.seq(At::Newest)?)
        })
    }

    /// Make a commit of what `write` does, and say its sequence number and what `write` answered. A write that does
    /// nothing, or rolls back all it did, commits nothing, and says the newest commit, which it read.
    ///
    /// # Errors
    ///
    /// What `write` answers, with nothing committed; [`Error::TooLarge`]; [`Error::Unknown`] if the append was
    /// refused; [`Error::Poisoned`]; and what the system and the tree refuse before the commit point.
    pub fn transact<T>(
        &mut self,
        write: impl FnOnce(&mut Db<S::File>) -> Result<T, tree::Error>,
    ) -> Result<(Seq, T), Error> {
        self.locked(|hold| {
            hold.open_write()?;
            let mut answer = None;
            let ran = write(&mut hold.tree).map(|answered| answer = Some(answered));
            hold.close_write(ran).map(|seq| (seq, answer.expect("a write that committed answered")))
        })
    }

    /// Begin a write that is held open across calls, and say the number it commits as: the writer lock is taken, and
    /// held until the write is committed ([`Hold::commit`]) or given up ([`Hold::give_up`]). Its calls are the tree's
    /// ([`Hold::tree`]). While it is open, whatever else of this process would take the writer lock is refused, and
    /// does not wait on a lock its own process holds.
    ///
    /// # Errors
    ///
    /// [`tree::Error::WriteOpen`] if a write is open; and as [`Hold::transact`] before its write, nothing being open
    /// then.
    pub fn begin(&mut self) -> Result<Seq, Error> {
        self.locked_open(|hold| hold.open_write())
    }

    /// Begin a write held open from what `reader` read, its reads tracked ([`Db::track`]), as [`Hold::begin`] does,
    /// and say the number it commits as: what a unit held across calls becomes at its first write. It is refused if a
    /// commit since the reader's snapshot changed what was read: by the ranges the journal says each commit changed
    /// while it holds every one since ([`Hold::changes`]), and by the stamps once it does not: a range read of a tree
    /// by that tree's pages, and a name read without its tree's keys, or a range of names, by the catalog's. What was
    /// read is taken under the writer lock, while the reader's slot holds its
    /// snapshot, so that no look expires it after. Then `marks` marks are set ([`Db::savepoint`]), marks set before
    /// the write being marks at its start. The reader ends either way, and a refusal gives the write up.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] if a commit since changed what was read; [`Error::Expired`] if the reader's snapshot
    /// expired, or the session is to be recovered, which expires every snapshot as a recovery since would have; and
    /// as [`Hold::begin`].
    pub fn begin_from(&mut self, reader: Reader<S>, marks: usize) -> Result<Seq, Error> {
        let seq = match self.begin() {
            Ok(seq) => seq,
            Err(Error::Poisoned) => return Err(Error::Expired),
            Err(refused) => return Err(refused),
        };
        if let Err(refused) = self.unchanged_since(reader, marks) {
            let _ = self.give_up();
            return Err(refused);
        }
        Ok(seq)
    }

    /// Whether the commits since `reader`'s snapshot left what it read as it was, the writer held; and if so, the
    /// marks set.
    fn unchanged_since(&mut self, mut reader: Reader<S>, marks: usize) -> Result<(), Error> {
        let read = reader.read(|tree| Ok(tree.tracked().unwrap_or_default()))?;
        let since = reader.seq();
        drop(reader);
        let changed = match self.changes(since)? {
            Some(commits) => commits.iter().any(|(_, changed)| read.meets(changed)),
            None => changed_by_stamps(&mut self.tree, &read, since)?,
        };
        if changed {
            return Err(Error::Changed);
        }
        for _ in 0..marks {
            self.tree.savepoint()?;
        }
        Ok(())
    }

    /// Commit the write that is open, and let the writer lock go: as [`Hold::transact`] commits what its closure did.
    ///
    /// # Errors
    ///
    /// [`tree::Error::NoWrite`] if none is open; and as [`Hold::transact`], the write given up whatever it answers.
    pub fn commit(&mut self) -> Result<Seq, Error> {
        if self.open.is_none() {
            return Err(Error::Tree(tree::Error::NoWrite));
        }
        self.unlocked_after(|hold| hold.close_write(Ok(())))
    }

    /// Give up the write that is open, and let the writer lock go.
    ///
    /// # Errors
    ///
    /// [`tree::Error::NoWrite`] if none is open; [`Error::Poisoned`] if a sync of what a load inside it filled
    /// failed, which ends the session; and what the system and the tree refuse of giving it up. It is given up all the
    /// same.
    pub fn give_up(&mut self) -> Result<(), Error> {
        if self.open.is_none() {
            return Err(Error::Tree(tree::Error::NoWrite));
        }
        self.unlocked_after(|hold| match hold.close_write(Err(tree::Error::NoWrite)) {
            Err(Error::Tree(tree::Error::NoWrite)) => Ok(()),
            Err(refused) => Err(refused),
            Ok(_) => unreachable!("a write given up commits nothing"),
        })
    }

    /// Let go of the write that is open as a thread that unwinds does: the tree's write is dropped and the
    /// lock let go, and the in-progress word left as it is, for the next writer to mend as a dead writer's.
    pub fn abandon(&mut self) {
        if self.open.take().is_some() {
            if self.tree.sync_failed() {
                self.lock.poison();
            }
            self.tree.abandon();
            self.takes_took = None;
            let _ = self.let_go_of_the_writer_lock();
        }
    }

    /// Whether a write is open across calls ([`Hold::begin`]).
    #[must_use]
    pub fn writing(&self) -> bool {
        self.open.is_some()
    }

    /// Under the writer lock, taken here: open a write with `open`, and keep the lock if it is opened; let it go if it
    /// is not, or if the thread unwinds.
    fn locked_open(&mut self, open: impl FnOnce(&mut Self) -> Result<Seq, Error>) -> Result<Seq, Error> {
        if self.open.is_some() {
            return Err(Error::Tree(tree::Error::WriteOpen));
        }
        self.system.lock(Lock::Writer, How::Exclusive, true)?;
        // The guard first: a mark that unwinds, as its wake may, lets the lock go.
        let mut locked = Locked { hold: self, unwinding: true };
        locked.hold.mark(Holder::Other);
        let opened = open(locked.hold);
        locked.unwinding = false;
        drop(locked);
        match opened {
            Ok(seq) => Ok(seq),
            Err(refused) => {
                let refused = self.as_in_session(refused);
                self.let_go_of_the_writer_lock()?;
                self.look_to_vouch();
                Err(refused)
            }
        }
    }

    /// Run `then` under the writer lock an open write holds, and let it go after, whatever `then` answers, and if the
    /// thread unwinds.
    fn unlocked_after<T>(&mut self, then: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        let mut locked = Locked { hold: self, unwinding: true };
        let answer = then(locked.hold);
        locked.unwinding = false;
        drop(locked);
        let answer = answer.map_err(|refused| self.as_in_session(refused));
        self.let_go_of_the_writer_lock()?;
        self.look_to_vouch();
        answer
    }

    /// What the tree refused, as what is so: in a session that is to be recovered, or was, a page the system gave up
    /// on is found damaged by whoever reads it first.
    fn as_in_session(&self, refused: Error) -> Error {
        match refused {
            Error::Tree(_) => self.in_session().err().unwrap_or(refused),
            refused => refused,
        }
    }

    /// Under the writer lock: make ready, begin the epoch if one is to be, and open the write at the next number.
    fn open_write(&mut self) -> Result<Seq, Error> {
        self.refused = None;
        let copy = self.ready()?;
        let copy = self.begun(copy)?;
        let seq = self.next(copy.committed).expect("an epoch with no place left was followed by another");
        self.lock.begin();
        // Where the transaction begins: what it appends is given up from here if it does not commit.
        let began = (self.journal.tail(), self.journal.chain());
        if let Err(refused) = self.tree.begin_as(seq) {
            self.lock.clear();
            return Err(refused.into());
        }
        self.open = Some(Open { seq, began });
        Ok(seq)
    }

    /// Under the writer lock: commit the write that is open if what was run in it answered `Ok`, and give it up if
    /// not, what it answered being what is refused. Nothing is open after.
    ///
    /// A write that did nothing, or whose rollbacks undid all it did, is given up as well, and answered with the
    /// newest commit, which it read: no number is taken, no record appended, and nothing woken. One that says it
    /// maintains has done that. A load's sync that failed under it ends the session all the same.
    fn close_write(&mut self, ran: Result<(), tree::Error>) -> Result<Seq, Error> {
        let Open { seq, began } = self.open.take().expect("a write is open");
        if ran.is_ok() && self.tree.done()?.is_empty() {
            let given_up = self.loads_synced().and_then(|()| {
                let read = self.tree.seq(At::Newest);
                self.tree.abort()?;
                Ok(read?)
            });
            self.lock.clear();
            return given_up;
        }
        match self.write(seq, began, ran) {
            Ok(()) => Ok(seq),
            Err(Error::Unknown) => Err(Error::Unknown),
            Err(refused) => {
                self.lock.clear();
                Err(refused)
            }
        }
    }

    /// Run `then` under the writer lock, and let it go whatever `then` answers: a process that lives lets go, one
    /// that unwinds included ([`Locked`]).
    fn locked<T>(&mut self, then: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        Ok(self.locked_if(true, then)?.expect("a lock waited for is given"))
    }

    /// [`Hold::locked`], waiting for the lock or not: none, and nothing is run, if it is not waited for and another
    /// process holds it.
    fn locked_if<T>(
        &mut self,
        wait: bool,
        then: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        // What would take the lock while a write is open is refused: the lock is this process's own.
        if self.open.is_some() {
            return Err(Error::Tree(tree::Error::WriteOpen));
        }
        if !self.system.lock(Lock::Writer, How::Exclusive, wait)? {
            return Ok(None);
        }
        // The guard first: a mark that unwinds, as its wake may, lets the lock go.
        let mut locked = Locked { hold: self, unwinding: true };
        locked.hold.mark(Holder::Other);
        let answer = then(locked.hold);
        locked.unwinding = false;
        drop(locked);
        let answer = answer.map_err(|refused| self.as_in_session(refused));
        self.let_go_of_the_writer_lock()?;
        self.look_to_vouch();
        answer.map(Some)
    }

    /// Mark why this process holds the writer lock, which it has just taken, before it looks at anything, and wake
    /// whoever waits for the lock (`LockFile::mark`): asked of the system only where somebody waits.
    fn mark(&mut self, holder: Holder) {
        // Counted first, before anything changes the file: one that dies after this has moved it. Where it is not as
        // this process's last take left it, the store's length is forgotten, and the write measures (W11).
        let found = self.lock.take();
        let unmoved = self.takes_left == Some(found);
        self.takes_left = None;
        self.takes_took = Some(found.wrapping_add(1));
        if !unmoved {
            self.tree.store_mut().forget_length();
        }
        if self.lock.mark(holder) {
            let _ = self.system.wake(WAKE);
        }
    }

    /// Whether a record that vouches is wanted: no write of this process's is open, the session is not poisoned, its
    /// epoch is begun, no commit is in progress, every commit is durable, and the newest record published does not
    /// carry that (`docs/track.md`, D2c).
    fn vouch_wanted(&self) -> bool {
        let durable = self.lock.durable();
        self.open.is_none()
            && !self.lock.generation().poisoned
            && !self.epoch_not_begun()
            && !self.lock.state().in_progress
            && durable != Seq::NONE
            && durable == self.lock.committed()
            && self.lock.carried() != durable
    }

    /// Look whether a record that vouches is wanted, and if it is, try the writer lock to append it
    /// ([`Hold::vouch`]): once a sync returns, the one that made it durable and one another's answered, and once a hold
    /// but a vouch's is let go of. Where the lock is held, the word says why: behind a vouch it waits for the lock,
    /// woken at each mark and each letting go, and reads the word again; behind anything else it leaves the record
    /// to the holder, who looks once it lets go. The wait gives up by the clock, as the sync lock's does: giving up
    /// costs only freshness, as does any refusal on the way, which is not the caller's to have.
    ///
    /// It ends: the lock is taken to vouch at most once, the word read once a try, and a try made once at first, once
    /// more as it is first counted among the waiters, and once for each wake while it waits, which the clock bounds.
    fn look_to_vouch(&mut self) {
        if !self.vouch_wanted() {
            return;
        }
        self.vouch_looks[0] += 1;
        Looking { hold: self, waiting: false }.look();
    }

    /// Under the writer lock, just taken: mark it a vouch's, look again under it, append the record if it is wanted,
    /// and let the lock go without looking again. The record is not synced: what it says is of the commits before
    /// it, which are, and a reader takes it for them and reads it again as any record after them.
    fn vouch(&mut self) -> Result<(), Error> {
        // The guard first: a mark that unwinds, as its wake may, lets the lock go.
        let mut locked = Locked { hold: self, unwinding: true };
        locked.hold.mark(Holder::Vouch);
        let appended = locked.hold.vouch_under_the_lock();
        locked.unwinding = false;
        drop(locked);
        self.let_go_of_the_writer_lock()?;
        appended
    }

    /// The look and the append of a vouch, under the lock.
    fn vouch_under_the_lock(&mut self) -> Result<(), Error> {
        if !self.vouch_wanted() {
            return Ok(());
        }
        let copy = self.ready()?;
        let durable = self.lock.durable();
        if !self.vouch_wanted() || copy.committed != durable {
            return Ok(());
        }
        self.lock.begin();
        if let Err(refused) = self.journal.append(&mut self.system, Kind::Vouch, self.epoch, durable, &[]) {
            // Nothing is committed by it: what it appended is given up as a refused part is, from the tail the copy
            // in use names, which the next append writes over.
            let _ = self.journal.give_up(&mut self.system, copy.tail, copy.chain);
            self.lock.clear();
            return Err(refused.into());
        }
        // The tail is past the record, which publishes nothing by being there: the copy in use is as it was but for
        // that.
        let words = Words { tail: self.journal.tail(), chain: self.journal.chain(), ..copy };
        self.lock.write_words(1 - self.lock.state().in_use, &words);
        self.lock.switch();
        self.lock.store_carried(durable);
        self.lock.clear();
        self.vouched += 1;
        Ok(())
    }

    /// Let the writer lock go, then bump the wake word and wake whoever sleeps on it: one that waits for a commit, and
    /// one that tries the lock between sleeps, which finds it free. Woken before the lock is let go, the second would
    /// be refused and sleep its whole bound; and a write that commits nothing wakes it too.
    fn let_go_of_the_writer_lock(&mut self) -> Result<(), Error> {
        self.takes_left = self.takes_took.take();
        let unlocked = self.system.unlock(Lock::Writer);
        self.lock.bump_wake();
        let _ = self.system.wake(WAKE);
        Ok(unlocked?)
    }

    /// Under the writer lock: refuse a poisoned session, mend what a dead writer left, and follow the commit the
    /// copy in use names. Say what that copy says.
    fn ready(&mut self) -> Result<Words, Error> {
        let generation = self.lock.generation();
        if generation.poisoned {
            return Err(Error::Poisoned);
        }
        if generation.number != self.attached {
            return Err(Error::Expired);
        }
        // The session's epoch is the lock file's, whoever began it, or the one to begin at its first write: what mend
        // numbers the next commit in, and what a number is of this session or of one before by.
        if let Some(epoch) = self.lock.session_epoch() {
            self.epoch = epoch;
        }
        // Another process that had the lock may have cut the file short or grown it since this one last knew how long
        // it is, and its mark forgot the length then; where nobody has had it since, the length the store knows is the
        // file's (W11). A build with checks asks there too, and holds the two equal.
        match self.tree.store().length() {
            Some(length) => {
                #[cfg(debug_assertions)]
                assert_eq!(
                    length,
                    self.tree.store().file().len(),
                    "nobody has taken the writer lock since this process let it go, and the file's length moved"
                );
                let _ = length;
            }
            None => self.tree.store_mut().measure(),
        }
        if self.lock.state().in_progress {
            self.mend()?;
        }
        let copy = self.lock.words(self.lock.state().in_use);
        self.follow(&copy)?;
        self.hold_out()?;
        // Under the lock, with nothing in progress, every record and every page written is of a commit the copy names
        // or before, but for what a dead writer left, which nothing reaches.
        self.journal.since(copy.committed);
        self.opened_after = self.opened_after.min(copy.committed);
        self.look(copy.committed)?;
        Ok(copy)
    }

    /// Hold back what is held: by the checkpoint a recovery may start from, and by every reader, each looked at once.
    /// One look is for one commit, `newest` being the newest published, its root and its number stored: a reader that
    /// starts after the look holds that or a newer one, so what `newest` does not use is free to the commit, and what
    /// the commit stops using is not free to another before another look.
    ///
    /// While the membership word is as it was when this process last listed the others, it looks at the blocks it
    /// listed then and asks the system nothing (`readers::list`). A listing is kept with the word as loaded before it.
    fn look(&mut self, newest: Seq) -> Result<(), Error> {
        let now = self.system.now();
        let members = self.lock.members();
        let others = match self.listed.take() {
            Some((value, blocks)) if value == members => blocks,
            _ => readers::list(&mut self.system)?,
        };
        let me = self.system.me();
        // Its own, made by its readers since it last looked.
        for block in self.own.len() as u32..self.blocks {
            let slots = self.system.slots(me, block, readers::WORDS)?.expect("a process's own block is made");
            self.own.push(Rc::new(slots));
        }
        let own = self.own.iter().map(Rc::as_ref);
        let readers = readers::look_through(others.iter().chain(own), newest, now, self.lease);
        self.listed = Some((members, others));
        self.oldest_reader = readers;
        let checkpoint = held_checkpoint(self.lock.checkpoints())
            .or_else(|| Some(self.lock.first_noted()).filter(|first| *first != Seq::NONE));
        let floor = [checkpoint, readers].into_iter().flatten().min();
        self.tree.hold_back(floor);
        Ok(())
    }

    /// Have the tree give out nothing that is leased, as the lock file has it.
    fn hold_out(&mut self) -> Result<(), Error> {
        let leased: Vec<Extent> = self.lock.leases().map(|(_, _, extent)| extent).collect();
        Ok(self.tree.hold_out(&leased)?)
    }

    /// End the leases of processes that are gone, under the writer lock and with nothing left to mend: a dead writer's
    /// record may be all else that says what it was linking is not free.
    fn end_the_gone_s_leases(&mut self) -> Result<(), Error> {
        let me = self.system.me();
        let others: Vec<(usize, u64)> =
            self.lock.leases().filter(|(_, whose, _)| *whose != me).map(|(entry, whose, _)| (entry, whose)).collect();
        for (entry, whose) in others {
            if self.system.lock(Lock::Of(whose), How::Shared, false)? {
                self.system.unlock(Lock::Of(whose))?;
                self.lock.end_lease(entry);
            }
        }
        Ok(())
    }

    /// Lease an extent of `pages` pages, one after another, to write into outside the writer lock: no commit is given any
    /// of it until the lease ends. Nothing is journaled, and it goes with this process if that dies. The file is made to
    /// hold it here, under the lock, so that writing into it never grows the file (`docs/design.md`, Giving space back).
    ///
    /// # Errors
    ///
    /// [`Error::NoLease`] if every entry is taken, [`Error::Poisoned`] and [`Error::Expired`], and what the system refuses.
    ///
    /// # Panics
    ///
    /// If `pages` is zero.
    pub fn lease(&mut self, pages: u64) -> Result<Lease, Error> {
        assert!(pages > 0, "an extent has a page");
        self.locked(|hold| {
            hold.ready()?;
            hold.end_the_gone_s_leases()?;
            hold.hold_out()?;
            if hold.lock.leases().count() == LEASES {
                return Err(Error::NoLease);
            }
            let first = hold.tree.leasable(pages);
            let extent = (first, pages);
            let page = PageNumber::new(first)
                .filter(|_| first.checked_add(pages).is_some_and(|end| end <= 1 << 48))
                .ok_or(Error::System(Fault::Full))?;
            // The file holds it before it is anybody's.
            let leased: Vec<Extent> = hold.lock.leases().map(|(_, _, extent)| extent).chain([extent]).collect();
            hold.tree.hold_out(&leased)?;
            hold.tree.store_mut().room_for(first + pages).map_err(tree::Error::from)?;
            let entry = hold.lock.lease(hold.system.me(), extent).expect("an entry is free");
            Ok(Lease { entry, first: page, pages })
        })
    }

    /// Write bytes into a leased extent, from its page `skip` on, outside any lock. What is left of the last page is zero.
    ///
    /// # Errors
    ///
    /// What the system refuses: some of the bytes may be written, in pages nothing refers to.
    ///
    /// # Panics
    ///
    /// If they are more than is leased.
    pub fn fill(&mut self, lease: &Lease, skip: u64, bytes: &[u8]) -> Result<(), Error> {
        let pages = (bytes.len() as u64).div_ceil(self.tree.store_mut().page_size() as u64);
        assert!(skip.checked_add(pages).is_some_and(|end| end <= lease.pages), "it is written within what is leased");
        let page = PageNumber::new(lease.first.get() + skip).expect("it is within what is leased");
        Ok(self.tree.store_mut().fill(page, bytes).map_err(tree::Error::from)?)
    }

    /// Begin to build a tree of `layout` aside, from rows given in order ([`Hold::load`]): its pages go into extents
    /// leased for it outside the writer lock, which a write plants ([`tree::Db::plant`]). They are stamped with the
    /// newest commit there is, or the first there can be: a number before any commit's that can plant it.
    ///
    /// # Errors
    ///
    /// [`tree::Error::FieldUnsound`] for a layout no tree may have.
    pub fn begin_load(&mut self, layout: tree::Layout) -> Result<Loading, Error> {
        let stamp = self.lock.committed();
        Ok(Loading { load: tree::Load::new(layout, stamp)?, leases: Vec::new() })
    }

    /// Give a tree being built aside a row past every row given before. A leaf it fills is written, into an extent
    /// leased for it if what it has is full.
    ///
    /// # Errors
    ///
    /// [`tree::Error::OutOfOrder`] and [`tree::Error::ValueLacksField`]; what [`Hold::lease`] refuses; and what the
    /// system refuses as a leaf is written. The load is then as it was, and may be given the row again.
    pub fn load(&mut self, loading: &mut Loading, key: &[u8], value: &[u8]) -> Result<(), Error> {
        loop {
            match self.tree.load_row(&mut loading.load, key, value) {
                Err(tree::Error::NoRoom { pages }) => self.room(loading, pages)?,
                done => return Ok(done?),
            }
        }
    }

    /// Write the branches of a tree being built aside, sync it, and hold it to what it says of itself
    /// ([`tree::Db::hold_to`]): the tree, ready to be planted. None if it was given no row.
    ///
    /// # Errors
    ///
    /// As [`Hold::load`]; [`Error::Poisoned`] if the sync fails, as any of the data file does; and what reading it back
    /// refuses.
    pub fn loaded(&mut self, loading: &mut Loading) -> Result<Option<tree::Planted>, Error> {
        loop {
            match self.tree.loaded(&mut loading.load) {
                Err(tree::Error::NoRoom { pages }) => self.room(loading, pages)?,
                // Its sync is a sync of the data file, and one that fails ends the session as any does.
                _ if self.tree.sync_failed() => {
                    self.lock.poison();
                    return Err(Error::Poisoned);
                }
                done => return Ok(done?),
            }
        }
    }

    /// Lease a tree being built aside an extent of at least `pages` pages, and as many as it has filled.
    fn room(&mut self, loading: &mut Loading, pages: u64) -> Result<(), Error> {
        let lease = self.lease(pages.max(loading.load.pages()).max(LOAD_PAGES))?;
        loading.load.give((lease.first.get(), lease.pages));
        loading.leases.push(lease);
        Ok(())
    }

    /// Put on the medium what was written into leased extents. It is a sync of the data file, and one that fails ends the
    /// session as any does.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] if it fails.
    pub fn sync_fills(&mut self) -> Result<(), Error> {
        if self.tree.store_mut().sync().is_err() {
            self.lock.poison();
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// The entries of the leases a write's links and plants are within, which are this process's: one for each extent.
    /// What they name may be within what the write took of its own instead, each page once.
    fn linked(&self, done: &[tree::Done]) -> Result<Vec<usize>, Error> {
        let (me, size) = (self.system.me(), self.tree.store().page_size() as u64);
        let (taken, mut planted) = (self.tree.taken(), Vec::<Extent>::new());
        let mut entries = Vec::new();
        for done in done {
            for (first, pages) in tree::named(done, size) {
                let end = first + pages;
                if taken.iter().any(|(at, pages)| *at <= first && end <= at + pages) {
                    if planted.iter().any(|(at, pages)| *at < end && first < at + pages) {
                        return Err(Error::NotLeased);
                    }
                    planted.push((first, pages));
                    continue;
                }
                let within = self
                    .lock
                    .leases()
                    .find(|(_, whose, (at, pages))| *whose == me && *at <= first && end <= at + pages);
                match within {
                    Some((entry, ..)) if !entries.contains(&entry) => entries.push(entry),
                    Some(_) => return Err(Error::NotLeased),
                    None => return Err(Error::NotLeased),
                }
            }
        }
        Ok(entries)
    }

    /// What has been filled into a lease, as a value that lies in pages of its own: `len` bytes of it, from its first page,
    /// synced and then read back and hashed. What a write links with [`Db::link`](tree::Db::link), in a commit that ends
    /// the lease. Its last page is read to its end, since a value's pages are filled out with zeros past it
    /// (`format::leaf::Spill`); what is leased past that page is no part of it, and is free once the lease ends.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] if the sync fails, as any of the data file does; what reading it back refuses; and
    /// [`tree::Error::NotTheTree`] as [`Error::Tree`] if a byte of its last page past `len` is not zero: what was filled
    /// past `len` there, which no value is.
    ///
    /// # Panics
    ///
    /// If `len` is more than is leased, or no more than a cell may hold, which is not a value that lies elsewhere.
    pub fn sealed(&mut self, lease: &Lease, len: u64) -> Result<Spill, Error> {
        let size = self.tree.store().page_size() as u64;
        assert!(len <= lease.pages * size, "it is within what is leased");
        assert!(len > tree::LIFTED as u64 && len > size / 4, "it is longer than a cell holds");
        self.sync_fills()?;
        // Read back a piece at a time, so that what is held in memory does not grow with the value.
        let mut piece = alloc::vec![0; usize::try_from(len.min(SEALED_PIECE)).expect("it is a piece")];
        let (store, mut hashing, mut at) = (self.tree.store_mut(), Blake3::new(), 0);
        while at < len {
            let piece = &mut piece[..usize::try_from((len - at).min(SEALED_PIECE)).expect("it is a piece")];
            store.read_spilled(lease.first, at, piece).map_err(tree::Error::from)?;
            hashing.update(piece);
            at += piece.len() as u64;
        }
        let mut tail = alloc::vec![0; usize::try_from(len.next_multiple_of(size) - len).expect("less than a page")];
        store.read_spilled(lease.first, len, &mut tail).map_err(tree::Error::from)?;
        if tail.iter().any(|byte| *byte != 0) {
            return Err(Error::Tree(tree::Error::NotTheTree(Malformed::Reserved)));
        }
        Ok(Spill { len, page: lease.first, hash: hashing.finish_128(), head: false })
    }

    /// End a lease: what it held is free again, if nothing was linked to it. Nothing of the session is asked, so a process
    /// a recovery expired may let go of what it had.
    ///
    /// # Errors
    ///
    /// What the system refuses.
    pub fn end_lease(&mut self, lease: Lease) -> Result<(), Error> {
        self.end_leases(core::slice::from_ref(&lease), false)
    }

    /// End leases of this process's, and then, if `session`, say whether the session is the one it attached under: they
    /// are ended either way, since a recovery leaves the leases of a process that lives.
    fn end_leases(&mut self, leases: &[Lease], session: bool) -> Result<(), Error> {
        self.locked(|hold| {
            let me = hold.system.me();
            for lease in leases {
                // Ended by its link already, its entry may be another's since.
                let still = hold.lock.leases().any(|(entry, whose, extent)| {
                    entry == lease.entry && whose == me && extent == (lease.first.get(), lease.pages)
                });
                if still {
                    hold.lock.end_lease(lease.entry);
                }
            }
            if session { hold.in_session() } else { Ok(()) }
        })
    }

    /// Give the system back what is free, where `least` pages or more of it lie together (`docs/design.md`, Giving space
    /// back), and say how many pages were given back.
    ///
    /// 1. Under the writer lock, the file is cut short at the free pages that end what has been given out, if they
    ///    are as many, but never lower than what is leased: a writer fills that outside the lock. Pages past where
    ///    it is cut are still given out, and whoever takes one grows the file again.
    /// 2. Under the same lock, each other free extent as long, largest first, is leased, as far as the file goes:
    ///    what waits is not free, and is read yet. No more than half the lease entries are taken.
    /// 3. Outside the lock, each is punched and its lease ended. No commit is given it meanwhile.
    ///
    /// What the system will not do is no error: a file that is not cut short, or a hole that is not punched, is as
    /// it was, and is still free. A punch the system refuses may leave some of it zero, which nothing reads.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] and [`Error::Expired`], and what the system refuses of the lock or of growing the file.
    ///
    /// # Panics
    ///
    /// If `least` is zero.
    pub fn give_back(&mut self, least: u64) -> Result<u64, Error> {
        Ok(self.give_back_if(true, least, true)?.unwrap_or(0))
    }

    // SCRATCH (W16 churn), never to merge: `cut_tail` false leaves the free tail the file has, for the writer to take
    // without growing the file while a checkpoint's sync is in flight.
    fn give_back_if(&mut self, wait: bool, least: u64, cut_tail: bool) -> Result<Option<u64>, Error> {
        assert!(least > 0, "an extent has a page");
        let leased = self.locked_if(wait, |hold| {
            hold.ready()?;
            hold.end_the_gone_s_leases()?;
            hold.hold_out()?;
            let me = hold.system.me();
            let store = hold.tree.store_mut();
            let (end, mut file) = (store.end(), store.room());
            let mut free: Vec<Extent> = hold.tree.space().free().collect();
            let mut cut = 0;
            // Free pages that end what was given out, as many as are given back: what else is past them the file grew
            // by ahead of being asked, and goes with them. They are above all that is leased, which is held out of what
            // is free and given out past, so the file is cut no lower than what is leased.
            if let Some(&(to, _)) = free.last().filter(|(first, pages)| first + pages == end)
                && cut_tail
                && end - to >= least
                && to < file
                && hold.tree.store_mut().cut(to).is_ok()
            {
                cut = file - to;
                file = to;
            }
            // What is past the file is given back already.
            free.iter_mut().for_each(|(first, pages)| *pages = (*pages).min(file.saturating_sub(*first)));
            free.retain(|(_, pages)| *pages >= least);
            free.sort_by_key(|&(first, pages)| (core::cmp::Reverse(pages), first));
            let entries = if wait { (LEASES / 2).saturating_sub(hold.lock.leases().count()) } else { 0 };
            let mut leases = Vec::new();
            // Leased in the lock file, where other processes hold it out. This one gives nothing out until they end.
            for extent in free.into_iter().take(entries) {
                let entry = hold.lock.lease(me, extent).expect("an entry is free");
                let first = PageNumber::new(extent.0).expect("a free page is a page");
                leases.push(Lease { entry, first, pages: extent.1 });
            }
            Ok((cut, leases))
        })?;
        let Some((mut given, leases)) = leased else { return Ok(None) };
        for lease in &leases {
            if self.tree.store_mut().punch(lease.first, lease.pages).is_ok() {
                given += lease.pages;
            }
        }
        // Nothing leased, nothing to end: and a giving back that does not wait leases nothing, so it takes no second
        // turn, which would wait. Its first turn said whether the session is the one it attached under.
        if !leases.is_empty() {
            self.end_leases(&leases, true)?;
        }
        Ok(Some(given))
    }

    /// Set how long a reader's lease is, in the system's milliseconds: what this process's writes give a reader
    /// before they mark it expired.
    pub fn set_lease(&mut self, lease: u64) {
        self.lease = lease;
    }

    /// Begin a read: a slot of this process's own, and the snapshot it comes to hold (`readers::start`), whose tree
    /// is the one the root word names once the slot holds a number. Nothing is waited for and nothing is locked.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] if the session is to be recovered, [`Error::Expired`] if the snapshot was marked
    /// expired before its root was read, and what the system and the tree refuse.
    pub fn read(&mut self) -> Result<Reader<S>, Error> {
        self.begin_read(false)
    }

    /// Begin a read as [`Hold::read`] does, in a slot that is kept: no writer marks it expired, however far behind
    /// the newest commit it is and however long it is held, so what it holds is not used again until it ends, its
    /// process's lock goes, or a recovery moves the generation on (`readers`, a kept slot). A running backup is one.
    ///
    /// # Errors
    ///
    /// As [`Hold::read`].
    pub fn read_kept(&mut self) -> Result<Reader<S>, Error> {
        self.begin_read(true)
    }

    fn begin_read(&mut self, kept: bool) -> Result<Reader<S>, Error> {
        let generation = self.lock.generation();
        if generation.poisoned {
            return Err(Error::Poisoned);
        }
        if generation.number != self.attached {
            return Err(Error::Expired);
        }
        let me = self.system.me();
        let (slots, at) = 'found: {
            for block in 0.. {
                // A block this hold has mapped is not asked for again. One it has not is the next in order: its
                // writer's look maps every one made, and a read maps the one it makes.
                let slots = match self.own.get(block as usize) {
                    Some(slots) => Rc::clone(slots),
                    None => {
                        let made = self.system.slots(me, block, readers::WORDS)?;
                        let slots = Rc::new(made.expect("a process's own block is made"));
                        debug_assert_eq!(self.own.len(), block as usize, "blocks are mapped in order");
                        self.own.push(Rc::clone(&slots));
                        slots
                    }
                };
                if block >= self.blocks {
                    // Made, and added for before a slot in it is marked: a writer that kept its listing lists again.
                    self.lock.join_members();
                    self.blocks = block + 1;
                }
                if let Some(at) = (0..readers::SLOTS).find(|at| slots.load(2 * at) == 0) {
                    break 'found (slots, at);
                }
            }
            unreachable!("there is a block past every one in use")
        };
        let held = loop {
            let now = if kept { readers::KEPT } else { self.system.now() };
            if let Started::Holding(held) = readers::start(&*slots, at, now, || self.lock.committed()) {
                break held;
            }
        };
        let lock = Rc::clone(&self.lock);
        let root = self.lock.root();
        let left = Rc::clone(&self.left);
        let mut reader = Reader { slots, at, lock, generation: self.attached, held, seq: held, db: None, left };
        // What the reader before left, if it read under this attachment: one of an attachment before read through
        // that one's store, and what it kept is dropped with it.
        let before = self.left.borrow_mut().take().filter(|left| left.attached == self.attached);
        let db = match before {
            // The tree of the very commit this slot holds, where that is still the committed number now that the
            // slot holds it: it is this snapshot's, whole, and nothing is read for it. The number is looked at again
            // because a slot does not keep the commit it holds whole by holding it: a commit published between the
            // reader's load of the number and its slot's holding it was looked for by no writer, and the next may
            // use again what that one freed. With the number unchanged once the slot holds it, every commit after
            // is published after, and its writer's look finds the slot.
            Some(Left { of: Some(of), db, .. }) if of == held && self.lock.committed() == held => Ok((db, held)),
            // A tree of another commit: its pages are kept, and this commit's root is read from the file.
            Some(Left { mut db, .. }) => db.follow_root_to_read(held, root).map(|seq| (db, seq)),
            None => {
                let store = match &self.reading {
                    Some((attached, store)) if *attached == self.attached => Ok(Rc::clone(store)),
                    _ => Store::reading(self.system.data()?).map(Rc::new).map_err(tree::Error::Store),
                };
                if let Ok(store) = &store {
                    self.reading = Some((self.attached, Rc::clone(store)));
                }
                // The reader's slot holds the commit it reads, so it may read a leaf by parts (R13). A tree a reader
                // left was told so when it was made here.
                store.map(Db::shared).and_then(|mut db| {
                    db.read_leaves_in_parts();
                    db.follow_root_to_read(held, root).map(|seq| (db, seq))
                })
            }
        };
        match db {
            Ok((db, seq)) => {
                reader.db = Some(db);
                reader.seq = seq;
                reader.check().map(|()| reader)
            }
            Err(refused) => Err(reader.check().err().unwrap_or(Error::Tree(refused))),
        }
    }

    /// Take a checkpoint of the newest commit, and say which commit it is of: none if a checkpoint as new is
    /// published already.
    ///
    /// In design.md's steps: note the commit and its words under the writer lock, and write again what this process
    /// does not vouch for of the pages it reaches; sync the data file; once the
    /// commit is durable, under the writer lock and the in-progress word, append its checkpoint record; sync the
    /// journal through it, and publish it, if it is newer than the one published; and delete every segment wholly
    /// before the record of the commit of the checkpoint before it. Then give back to the system what is free, as
    /// [`Hold::give_back`] does, where [`GIVES_BACK`] pages lie together.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] if a sync fails, which poisons; [`Error::Unknown`] if the append is refused; and what
    /// the system and the journal refuse. [`Error::Poisoned`] or [`Error::Expired`] too if the session is found ended
    /// as it gives back, the checkpoint perhaps published.
    pub fn checkpoint(&mut self) -> Result<Option<Seq>, Error> {
        self.checkpoint_if(true)
    }

    /// [`Hold::checkpoint`], but never waiting for the writer lock: where another process holds it, the checkpoint
    /// goes no further, and is left as one whose checkpointer died there, which blocks nobody and which the next
    /// makes good. None if it was not published. It cuts the file short and punches no hole: the lease a hole is
    /// punched through is ended under the lock, which would be waited for.
    ///
    /// # Errors
    ///
    /// As [`Hold::checkpoint`].
    pub fn checkpoint_unless_writing(&mut self) -> Result<Option<Seq>, Error> {
        self.checkpoint_if(false)
    }

    fn checkpoint_if(&mut self, wait: bool) -> Result<Option<Seq>, Error> {
        self.refused = None;
        let noted = self.locked_if(wait, |hold| {
            let copy = hold.ready()?;
            hold.end_the_gone_s_leases()?;
            hold.write_again(&copy)?;
            // Before there is a checkpoint nothing is held, and what commits are given meanwhile could be its pages.
            if hold.lock.first_noted() == Seq::NONE {
                hold.lock.store_first_noted(copy.committed);
            }
            Ok(copy)
        })?;
        let Some(noted) = noted else { return Ok(None) };
        let seq = noted.committed;
        // The data file and then the journal, under the sync lock and no writer lock, so that its syncs are in flight one
        // at a time with everybody's and commits go on meanwhile (design.md, Group sync). A checkpoint record is of a
        // durable commit: the journal's sync notes everything committed, as a round's does.
        let synced = self.under_the_sync_lock(|hold| {
            if hold.tree.store_mut().sync().is_err() {
                hold.lock.poison();
                return Err(Error::Poisoned);
            }
            match hold.noted_without_the_lock() {
                Some(noted) => hold.synced(noted).map(Some),
                None => Ok(None),
            }
        })?;
        // What must append again first, or looked as a commit was published, syncs as a round does, its sync lock taken
        // under the writer lock. A sync with nothing to do does nothing.
        if synced.is_none() && self.sync_if(wait, false, None)?.is_none() {
            return Ok(None);
        }
        let appended = self.locked_if(wait, |hold| {
            let copy = hold.ready()?;
            let (before, _) = hold.lock.checkpoints();
            if before >= seq {
                return Ok(None);
            }
            hold.lock.begin();
            let (content, root, space) = (noted.content, noted.catalog, noted.space);
            let kind = Kind::Checkpoint { seq, content, root, space, before };
            let durable = hold.lock.durable();
            if hold.journal.append(&mut hold.system, kind, hold.epoch, durable, &[]).is_err() {
                hold.lock.poison();
                return Err(Error::Unknown);
            }
            // The tail is past the record, which publishes nothing by being there: the copy in use is as it was
            // but for that.
            let words = Words { tail: hold.journal.tail(), chain: hold.journal.chain(), ..copy };
            hold.lock.write_words(1 - hold.lock.state().in_use, &words);
            hold.lock.switch();
            hold.lock.store_carried(durable);
            hold.lock.clear();
            Ok(Some((before, hold.lock.epoch().map(|(epoch, _)| epoch))))
        })?;
        let Some(Some((before, appended_in))) = appended else { return Ok(None) };
        // The record's sync, under the sync lock again and with the writer lock let go. It notes everything committed
        // as any sync does, where this process vouches for it: commits made while the data file synced and while the
        // record waited for the writer lock lie before the tail it notes, and their waiters are answered by it rather
        // than wait behind it for nothing and sync again. Where it does not vouch, or nothing is past the durable
        // number, it syncs the record alone.
        self.under_the_sync_lock(|hold| match hold.noted_without_the_lock() {
            Some(noted @ (_, _, Some(_))) => hold.synced(noted).map(|_| ()),
            _ if hold.journal.sync().is_err() => {
                hold.lock.poison();
                Err(Error::Poisoned)
            }
            _ => Ok(()),
        })?;
        let below = self.locked_if(wait, |hold| {
            hold.in_session()?;
            let (newest, _) = hold.lock.checkpoints();
            let (newest_at, _) = hold.lock.checkpoint_places();
            // Another published since its record was appended is what is held before it, which it does not say; and an
            // epoch begun since stands on an older one, and it is none.
            if newest != before || hold.lock.epoch().map(|(epoch, _)| epoch) != appended_in {
                return Ok(None);
            }
            hold.lock.store_checkpoints(seq, newest);
            hold.lock.store_checkpoint_places(noted.tail, newest_at);
            // The journal is kept from the record of the commit of the checkpoint before the newest.
            Ok(Some((newest != Seq::NONE).then_some(newest_at.segment)))
        })?;
        let Some(Some(below)) = below else { return Ok(None) };
        if let Some(below) = below {
            let trimmed = self.locked_if(wait, |hold| {
                hold.ready()?;
                let below = hold.kept_for_cursors(below)?;
                Ok(hold.journal.trim(&mut hold.system, below)?)
            })?;
            if trimmed.is_none() {
                return Ok(Some(seq));
            }
        }
        // The checkpoint is published whatever this does, and what it could not give back is free still: what the system
        // refuses is no error, and a session found ended is.
        match self.give_back_if(wait, GIVES_BACK, false) {
            Err(ended @ (Error::Poisoned | Error::Expired)) => Err(ended),
            _ => Ok(Some(seq)),
        }
    }

    /// Under the writer lock, before a checkpoint of the commit `copy` names syncs the data file: what the commit
    /// reaches that is stamped since the newest checkpoint and that this process does not vouch for, its descriptor
    /// opened since, is written again through it, so that its sync is told if it is not written back. What cannot be
    /// read back was given up on, and is a recovery's to make again.
    fn write_again(&mut self, copy: &Words) -> Result<(), Error> {
        let newest = self.lock.checkpoints().0;
        if self.opened_after <= newest || copy.committed <= newest {
            return Ok(());
        }
        if self.tree.write_again(newest, self.opened_after).is_err() {
            self.lock.poison();
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// The segment below which a trim may delete, `below` being what the checkpoints allow, kept for the feed's
    /// consumers (`feed.rs`): from the segment of the record that ends the transaction before the first commit
    /// after the oldest cursor, as the newest commit holds the cursors, so that the journal begins before that
    /// commit's first record and a reading of it knows it whole; but never more than the feed's cap of segments
    /// behind the tail for them, and never less than the checkpoints keep.
    fn kept_for_cursors(&mut self, below: u64) -> Result<u64, Error> {
        let Some(oldest) = self.tree.cursors(At::Newest)?.into_iter().map(|(_, seq)| seq).min() else {
            return Ok(below);
        };
        let (database, size) = (self.journal.database(), self.journal.size());
        let mut journal = Journal::open(&mut self.system, database, size)?;
        let mut reading = journal.read();
        let mut kept = below;
        // The segment of the last transaction's end read.
        let mut ended = None;
        while let Some((place, record)) = reading.next(&mut self.system)? {
            match record.kind {
                Kind::Commit { seq, .. } if seq > oldest => {
                    // With no end read before it, its consumer is behind whatever is kept.
                    kept = kept.min(ended.unwrap_or(place.segment));
                    break;
                }
                Kind::Part | Kind::Seal { .. } => {}
                _ => ended = Some(place.segment),
            }
        }
        // The cap shortens only what is kept for the cursors: never what the checkpoints keep, which a recovery
        // that falls back starts from.
        let tail = self.journal.tail().segment;
        let capped = self.feed_cap.map_or_else(|| self.journal.back(FEED_CAP), |cap| tail.saturating_sub(cap));
        Ok(kept.max(capped).min(below))
    }

    /// Keep the journal for the feed's consumers no more than `segments` behind its tail.
    pub fn set_feed_cap(&mut self, segments: u64) {
        self.feed_cap = Some(segments);
    }

    /// Make every commit made so far durable, as far as this process vouches for it, and say the durable number
    /// after.
    ///
    /// It notes the committed number and where its record ends, and where the durable number's ends, without waiting
    /// for a write held open (`held.rs`): a unit holds the writer across its caller's calls.
    /// - Where this thread's own write is open, under the lock it holds, of the commit before the write. What it
    ///   cannot vouch for, because its descriptor was opened after the record was written, it appends again in place,
    ///   all of it before where the write began, which giving the write up does not reach.
    /// - Elsewhere without the lock ([`LockFile::noted`]), where this process vouches for every record from the
    ///   durable number's on and has nothing to append again.
    /// - Otherwise under the lock, waiting for it: every segment between is opened, and what this process cannot
    ///   vouch for is appended again through its own descriptors.
    ///
    /// - Under the lock too, first, where the session's epoch is not begun: one a recovery that found nobody there left
    ///   to the first write, or one whose writer died between its record and its commit. It begins it, as the first
    ///   write would, and notes its epoch commit. Only that commit says where the epoch before ended, and a number of
    ///   that epoch is answered by it once it is durable ([`Hold::durable`]): a caller that holds the newest commit a
    ///   recovery kept is answered by a sync, with nothing written after.
    ///
    /// Then, outside the lock, the segments are synced, and the number noted is published durable. A sync that fails
    /// poisons the session.
    ///
    /// # Errors
    ///
    /// [`Error::Poisoned`] if the session is or if the sync failed, and what the system and the journal refuse.
    pub fn sync(&mut self) -> Result<Seq, Error> {
        self.refused = None;
        Ok(self.sync_if(true, true, None)?.expect("a lock waited for is given"))
    }

    /// [`Hold::sync`] for the commit of `seq`: answered once the durable number has come to it, or to the newest
    /// commit if `seq` is past that, though commits made since are not durable; for a number of an epoch before the
    /// newest commit's, once it has come to that epoch's first commit, which answers the number. A process whose commit a sync in
    /// flight noted is answered as that sync returns, and does not make the next for commits made after its own.
    ///
    /// # Errors
    ///
    /// As [`Hold::sync`].
    pub fn sync_to(&mut self, seq: Seq) -> Result<Seq, Error> {
        self.refused = None;
        Ok(self.sync_if(true, true, Some(seq))?.expect("a lock waited for is given"))
    }

    /// The commit a wait for `until` syncs to, the newest being `newest`: `until`, or the newest if it is past it; and,
    /// for a number of an epoch before the newest's, that epoch's first commit, its epoch commit. A number of an earlier
    /// epoch is answered by where its epoch ended, believed once the epoch commit after it is durable
    /// ([`Hold::durable`]); compared, it is before the durable number already, and a wait that synced to it would sync
    /// nothing and be answered nothing (issue 370, `crates/models/src/epochs.rs`).
    fn answered_by(until: Seq, newest: Seq) -> Seq {
        match until.epoch() < newest.epoch() {
            true => Seq::new(newest.epoch(), 1),
            false => until.min(newest),
        }
    }

    /// [`Hold::sync`], waiting for the writer lock or not: none, and nothing synced, if it is not waited for and
    /// another process holds it. One that does not `begin` leaves an epoch not begun to the next write or sync: a
    /// close or a checkpoint, which a session that only reads does not append for. With `until`, the commit waited for
    /// is that, or the newest if it is past it; without, the newest.
    fn sync_if(&mut self, wait: bool, begin: bool, until: Option<Seq>) -> Result<Option<Seq>, Error> {
        let synced = self.sync_round_if(wait, begin, until);
        // Whether it made what it noted durable or another's sync answered it, it looks: the one that made it durable
        // looks too, and this look is for its death between the two (D2c).
        if let Ok(Some(_)) = synced {
            self.look_to_vouch();
        }
        synced
    }

    /// [`Hold::sync_if`] but for the look after it.
    fn sync_round_if(&mut self, wait: bool, begin: bool, until: Option<Seq>) -> Result<Option<Seq>, Error> {
        // A thread whose write is open holds the writer lock, and tries the sync lock under it.
        if self.open.is_some() {
            self.in_session()?;
            let before = self.lock.words(self.lock.state().in_use).committed;
            let took = self.sync_lock(Some(before))?;
            if took == SyncLock::Enough {
                return Ok(Some(self.lock.durable()));
            }
            return self
                .as_taken(took, |hold| {
                    let noted = hold.noted_under_its_write()?;
                    hold.synced(noted)
                })
                .map(Some);
        }
        let beginning = begin && self.epoch_not_begun();
        let newest = self.lock.committed();
        let newest = until.map_or(newest, |until| Self::answered_by(until, newest));
        if !beginning {
            let took = self.sync_lock(Some(newest))?;
            if took == SyncLock::Enough {
                return Ok(Some(self.lock.durable()));
            }
            // What it notes is looked at under the lock it took, which is let go of if that unwinds.
            let synced = self.as_taken(took, |hold| match hold.noted_without_the_lock() {
                Some(noted) => hold.synced(noted).map(Some),
                None => Ok(None),
            })?;
            if synced.is_some() {
                return Ok(synced);
            }
            // It must append again, or a commit was being published as it looked, and that is the writer's to do: the
            // sync lock was let go, if it was taken and not passed, before the writer lock is taken, and it is tried
            // again under it.
        }
        if !wait {
            return self.locked_if(false, |hold| hold.round_under_the_writer_lock(beginning, newest));
        }
        // The writer lock is tried too, never waited for in a call, with the durable number looked at between tries: a
        // sync another makes meanwhile may cover the newest commit, and the round is answered. An epoch to begin is not
        // answered so, since only its commit says where the epoch before ended. Each sleep is bounded, as the sync
        // lock's is, and the loop ends by the lock or by the number.
        loop {
            let wake = self.lock.wake();
            if !beginning {
                self.in_session()?;
                if self.lock.durable() >= newest {
                    return Ok(Some(self.lock.durable()));
                }
            }
            if let Some(durable) = self.locked_if(false, |hold| hold.round_under_the_writer_lock(beginning, newest))? {
                return Ok(Some(durable));
            }
            self.system.wait(WAKE, wake, LOOK)?;
        }
    }

    /// Under the writer lock: the round of a sync that must append again or begin the session's epoch, with the sync
    /// lock tried under it. Answered without a sync once the durable number has come to `waited`, unless an epoch is
    /// begun, whose commit is then the one waited for.
    fn round_under_the_writer_lock(&mut self, beginning: bool, waited: Seq) -> Result<Seq, Error> {
        let copy = self.ready()?;
        let copy = if beginning { self.begun(copy)? } else { copy };
        let enough = if beginning { copy.committed } else { waited.min(copy.committed) };
        let took = self.sync_lock(Some(enough))?;
        if took == SyncLock::Enough {
            return Ok(self.lock.durable());
        }
        self.as_taken(took, |hold| {
            let noted = hold.noting(copy.committed, copy.tail)?;
            hold.synced(noted)
        })
    }

    /// Under the sync lock: sync the segments `noted` says, and publish what it noted durable, to the most of that and
    /// what the durable number was, since a checkpoint raises it too. Nothing synced if nothing is past it.
    fn synced(&mut self, (noted, to, from): (Seq, Place, Option<Place>)) -> Result<Seq, Error> {
        let Some(from) = from else { return Ok(self.lock.durable()) };
        if self.journal.sync_through(&mut self.system, from.segment, to.segment).is_err() {
            self.lock.poison();
            return Err(Error::Poisoned);
        }
        if self.lock.generation().poisoned {
            return Err(Error::Poisoned);
        }
        let durable = self.lock.raise_durable(noted);
        if durable == noted {
            self.lock.store_durable_at(to);
        }
        Ok(durable)
    }

    /// Take the sync lock (design.md, Group sync): tried and never waited for in a call, with the durable number
    /// looked at between tries and a sleep on the wake word, which a holder bumps as it lets the lock go. Held once it
    /// is; not held, and enough, once the durable number has come to `enough`, looked at under the lock as well, since
    /// the sync it waited behind may have covered it. With no `enough` it is taken whatever the durable number is, and
    /// the session is not looked at: for a sync of what numbers no commit, and for a recovery's, in a session poisoned
    /// until it is recovered.
    ///
    /// Passed, and not held, once it has been found held for [`GIVE_UP`] of the system's clock with the durable number
    /// unmoved, counted from the first try refused in the request and again from any refused after the number rose: a
    /// holder that makes no progress keeps nobody from durability, and the caller does without the lock what it would
    /// have done under it. The count goes on from one call to the next in a request (`Hold::refused`), so one passed
    /// that must append again passes the same holder at its first try under the writer lock. The number is looked at
    /// before the clock, so a waiter the holder's sync answered is answered and does not pass it.
    ///
    /// The loop ends by the lock, by the number or by the clock while the number stands, not by a count: the model
    /// holds that a waiter is answered while each process takes its steps (`crates/models/src/group_sync.rs`), and
    /// one starved of the lock for ever by others whose syncs raise the number is a run that no bounded model holds.
    /// Each sleep is bounded: a holder that dies is let go of by the system, and nobody bumps the word for it.
    fn sync_lock(&mut self, enough: Option<Seq>) -> Result<SyncLock, Error> {
        loop {
            let wake = self.lock.wake();
            if let Some(enough) = enough {
                self.in_session()?;
                if self.lock.durable() >= enough {
                    self.refused = None;
                    return Ok(SyncLock::Enough);
                }
            }
            if self.system.lock(Lock::Sync, How::Exclusive, false)? {
                // Guarded from the moment it is held: what is looked at under it may unwind, and the lock with it.
                let mut held = SyncLocked { hold: self, unwinding: true };
                held.hold.refused = None;
                let answered = enough.is_some_and(|enough| held.hold.lock.durable() >= enough);
                // Handed on held: the caller lets it go, under a guard of its own.
                held.unwinding = false;
                drop(held);
                if answered {
                    self.let_go_of_the_sync_lock()?;
                    return Ok(SyncLock::Enough);
                }
                return Ok(SyncLock::Held);
            }
            let (now, durable) = (self.system.now(), self.lock.durable());
            match self.refused {
                Some((since, at)) if at == durable => {
                    if now.saturating_sub(since) >= GIVE_UP {
                        self.passed += 1;
                        return Ok(SyncLock::Passed);
                    }
                }
                _ => self.refused = Some((now, durable)),
            }
            self.system.wait(WAKE, wake, LOOK)?;
        }
    }

    /// How many times this process gave up on the sync lock, its holder making no progress, and did without it what
    /// it would have done under it (design.md, Group sync).
    #[must_use]
    pub fn passed(&self) -> u64 {
        self.passed
    }

    /// How many records that vouch this process has appended (`docs/track.md`, D2c).
    #[must_use]
    pub fn vouched(&self) -> u64 {
        self.vouched
    }

    /// How many times this process waited, looking to vouch, behind another's vouch.
    #[must_use]
    pub fn vouched_waits(&self) -> u64 {
        self.vouched_waits
    }

    /// Of this process's looks to vouch: how many found a record wanted, and how many times they tried the writer lock
    /// and took it, and were refused it. A look takes it at most once, and is refused it at most twice more than it
    /// waits ([`Hold::vouched_waits`]): once to be counted among the waiters, and once as it leaves the record to
    /// another holder or gives up.
    #[must_use]
    pub fn vouch_looks(&self) -> (u64, u64, u64) {
        let [looks, taken, refused] = self.vouch_looks;
        (looks, taken, refused)
    }

    /// Run `then` as [`Hold::sync_lock`] came to: under the lock if it is held, letting it go after; without it if its
    /// holder was passed.
    fn as_taken<T>(&mut self, took: SyncLock, then: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        match took {
            SyncLock::Held => self.holding_the_sync_lock(then),
            SyncLock::Passed => then(self),
            SyncLock::Enough => unreachable!("what was enough is answered before"),
        }
    }

    /// Let the sync lock go, and wake whoever sleeps between tries of it: one woken for nothing looks and sleeps.
    fn let_go_of_the_sync_lock(&mut self) -> Result<(), Error> {
        let unlocked = self.system.unlock(Lock::Sync);
        self.lock.bump_wake();
        let _ = self.system.wake(WAKE);
        Ok(unlocked?)
    }

    /// Run `then` under the sync lock, taken whatever the durable number is, and let it go whatever `then` answers; or
    /// without it, if its holder was passed.
    fn under_the_sync_lock<T>(&mut self, then: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        let took = self.sync_lock(None)?;
        self.as_taken(took, then)
    }

    /// Run `then` with the sync lock held, and let it go after, as `then` unwinds too.
    fn holding_the_sync_lock<T>(&mut self, then: impl FnOnce(&mut Self) -> Result<T, Error>) -> Result<T, Error> {
        let mut held = SyncLocked { hold: self, unwinding: true };
        let answer = then(held.hold);
        held.unwinding = false;
        drop(held);
        let unlocked = self.let_go_of_the_sync_lock();
        let answer = answer?;
        unlocked?;
        Ok(answer)
    }

    /// The session's epoch, as the lock file has it, has no commit published yet: it is to be begun, or its writer
    /// died before its epoch commit was. Read without the lock, so a writer may begin it after: [`Hold::begun`],
    /// under the lock, begins nothing then.
    fn epoch_not_begun(&self) -> bool {
        let epoch = self.lock.session_epoch();
        epoch.is_some_and(|epoch| self.lock.committed().epoch() < epoch)
    }

    /// What a sync notes on the thread whose write is open, under the lock it holds: the commit the copy in use names,
    /// which is the one before the write, and where its record ends, which is where the write began.
    fn noted_under_its_write(&mut self) -> Result<(Seq, Place, Option<Place>), Error> {
        self.in_session()?;
        let copy = self.lock.words(self.lock.state().in_use);
        debug_assert_eq!(self.open.map(|open| open.began.0), Some(copy.tail), "the write began at the tail");
        self.noting(copy.committed, copy.tail)
    }

    /// What a sync notes without the writer lock: the commit the lock file names and where its record ends, as
    /// [`LockFile::noted`] reads them, if this process vouches for every record from the durable number's on. None if
    /// it does not, and would have to append again, which is the writer's to do; or if a commit was being published
    /// as they were read; or if the session has failed or this process is expired, which the writer's path answers.
    fn noted_without_the_lock(&self) -> Option<(Seq, Place, Option<Place>)> {
        if self.in_session().is_err() {
            return None;
        }
        let (committed, tail) = self.lock.noted()?;
        // The durable number first: where its record ends is stored after it rises, so is never ahead of it.
        let (durable, from) = (self.lock.durable(), self.lock.durable_at());
        if durable >= committed {
            return Some((committed, tail, None));
        }
        self.journal.vouches(from.segment, tail.segment, durable).then_some((committed, tail, Some(from)))
    }

    /// Under the writer lock: what a sync notes of `committed`, whose record ends at `tail`, appending again what this
    /// process cannot vouch for. What is not there to append again is gone with what the system gave up on.
    fn noting(&mut self, committed: Seq, tail: Place) -> Result<(Seq, Place, Option<Place>), Error> {
        let (durable, from) = (self.lock.durable(), self.lock.durable_at());
        if durable >= committed {
            return Ok((committed, tail, None));
        }
        if !self.journal.vouches(from.segment, tail.segment, durable)
            && let Err(refused) = self.journal.append_again(&mut self.system, from, tail, durable)
        {
            self.lock.poison();
            return Err(refused.into());
        }
        Ok((committed, tail, Some(from)))
    }

    /// Have the tree and the journal be as the copy says, if this process did not make that commit, or let go of a
    /// write by unwinding since it did.
    fn follow(&mut self, copy: &Words) -> Result<(), Error> {
        if self.tree.is_abandoned() || self.tree.seq(At::Newest)? != copy.committed {
            let followed = self.tree.follow(copy.committed, copy.catalog, copy.space);
            if let Err(refused) = followed {
                // What the newest commit says of the space is not there to read, and no checkpoint covers it: it was
                // given up on, and is a recovery's to make again from the journal.
                if copy.committed > self.lock.checkpoints().0 && !matches!(refused, tree::Error::WriteOpen) {
                    self.lock.poison();
                    return Err(Error::Poisoned);
                }
                return Err(refused.into());
            }
        }
        self.journal.at(copy.tail, copy.chain);
        Ok(())
    }

    /// The number of the commit after `committed`: the next of the session's epoch.
    fn next(&self, committed: Seq) -> Option<Seq> {
        match committed.epoch() == self.epoch {
            true => committed.next(),
            false => Some(Seq::new(self.epoch, 1)),
        }
    }

    /// A sync of what a load inside the write filled that failed ends the session, as any failed sync of the data file
    /// does: the system may have marked pages clean that it did not write, this write's or another's. The write is
    /// given up and refused as poisoned. Asked once a write: the tree tells it once.
    fn loads_synced(&mut self) -> Result<(), Error> {
        if self.tree.sync_failed() {
            self.lock.poison();
            self.tree.abort()?;
            return Err(Error::Poisoned);
        }
        Ok(())
    }

    /// Write, commit and publish as `seq`, the in-progress word set and the writer lock held.
    fn write(
        &mut self,
        seq: Seq,
        began: (Place, Option<Hash128>),
        answer: Result<(), tree::Error>,
    ) -> Result<(), Error> {
        self.loads_synced()?;
        if let Err(refused) = answer {
            self.tree.abort()?;
            return Err(Error::Tree(refused));
        }
        let done: Vec<_> = self.tree.done()?.to_vec();
        // What is linked is what this process leased: anything else is no value that was staged, or is another's.
        let linked = match self.linked(&done) {
            Ok(linked) => linked,
            Err(refused) => {
                self.tree.abort()?;
                return Err(refused);
            }
        };
        let ops: Vec<Op<'_>> = done.iter().map(tree::Done::op).collect();
        let Some(ends) = cut(&ops) else {
            // An operation no record holds is a value to be staged, which is stage 4's.
            self.tree.abort()?;
            return Err(Error::TooLarge);
        };
        // A write that filled pages of its own for its record to name, loads or values too long for a record, looks at
        // the flag again before its first record: another process's sync of what it filled may have failed meanwhile
        // and marked what this write filled clean unwritten, so that its own sync wrote nothing and its reading back
        // passed from the cache (`linking.rs`, `staging.rs`). A recovery's commit is made with the flag set, and fills
        // nothing.
        if !self.tree.taken().is_empty() && self.lock.generation().poisoned {
            self.tree.abort()?;
            return Err(Error::Poisoned);
        }
        // Every record but the last is a part, appended before anything is committed: one refused leaves the
        // transaction with no commit record, so nothing is committed, and what was appended is written over from
        // where the transaction began, which is where the next follow puts the tail.
        let mut from = 0;
        for &end in &ends[..ends.len() - 1] {
            let durable = self.lock.durable();
            if let Err(refused) =
                self.journal.append(&mut self.system, Kind::Part, self.epoch, durable, &ops[from..end])
            {
                let _ = self.journal.give_up(&mut self.system, began.0, began.1);
                self.tree.abort()?;
                return Err(refused.into());
            }
            from = end;
        }
        if let Err(refused) = self.tree.commit() {
            let _ = self.journal.give_up(&mut self.system, began.0, began.1);
            self.tree.abort()?;
            return Err(Error::Tree(refused));
        }
        self.append_commit(seq, &ops[from..])?;
        // A lease ends once its link is published, in the same turn (`linking.rs`).
        linked.into_iter().for_each(|entry| self.lock.end_lease(entry));
        Ok(())
    }

    /// Append the record of the tree's newest commit, `seq`, and publish it.
    fn append_commit(&mut self, seq: Seq, ops: &[Op<'_>]) -> Result<(), Error> {
        let content = self.tree.content(At::Newest)?;
        let kind = Kind::Commit { seq, content };
        let durable = self.lock.durable();
        if let Err(refused) = self.journal.append(&mut self.system, kind, self.epoch, durable, ops) {
            // The record may be whole on the medium, and then it is a commit: nothing may be built on the tree
            // as this process has it until a recovery has said which.
            self.lock.poison();
            let _ = refused;
            return Err(Error::Unknown);
        }
        self.publish(seq, content, durable);
        Ok(())
    }

    /// Publish the tree's newest commit: its words into the copy not in use, the switch, the root word and the
    /// committed number, and the word cleared. It wakes nobody: the writer lock is still held, and its let go, which
    /// follows, wakes (`let_go_of_the_writer_lock`).
    fn publish(&mut self, seq: Seq, content: hardwood_format::hash::Hash128, carried: Seq) {
        // Both are of the newest commit, which is there: asked of it they cannot be refused.
        let root = self.tree.root(At::Newest).expect("the newest commit is there");
        let words = Words {
            committed: seq,
            tail: self.journal.tail(),
            chain: self.journal.chain(),
            catalog: root.map(|root| (root.child, root.height)),
            content,
            space: self.tree.space_of(At::Newest).expect("the newest commit is there"),
        };
        let other = 1 - self.lock.state().in_use;
        self.lock.write_words(other, &words);
        self.lock.switch();
        self.lock.store_carried(carried);
        self.lock.store_root(root.map(|root| (root.child.page, root.height)));
        self.lock.store_committed(seq);
        self.lock.clear();
        // Whoever waits for the commit is woken as the writer lock is let go, which follows in the same call: woken
        // here, a process that tries the writer lock would find it held, and sleep its whole bound.
    }

    /// What a writer does that finds the in-progress word set.
    fn mend(&mut self) -> Result<(), Error> {
        let copy = self.lock.words(self.lock.state().in_use);
        self.lock.store_root(copy.catalog.map(|(child, height)| (child.page, height)));
        self.lock.store_committed(copy.committed);
        self.follow(&copy)?;
        // A dead writer's lease is there yet, and what it was linking is spared as any lease is; what its record names
        // is held out as well, below, once the record is read.
        self.hold_out()?;
        // With no place left in its epoch, the next commit is the next epoch's, which this process does not know
        // to be begun: nothing at the tail is a commit, and it is written over.
        let Some(seq) = self.next(copy.committed) else {
            // Zeroed with what follows it, since nothing says where what the dead writer cut short ends.
            let _ = self.journal.zero_past(&mut self.system, copy.tail);
            self.lock.clear();
            return Ok(());
        };
        // What is in a segment this opens may be of the commit in progress, and of any before it: all was written
        // before now, and this process vouches for none of it.
        self.journal.since(seq);
        // Whole records at the tail that follow the one before, parts and then the next commit, are a commit. Parts
        // with no commit after them are a transaction whose writer died first, and are written over.
        let mut reading = self.journal.read();
        let mut ops: Vec<tree::Done> = Vec::new();
        let found = loop {
            let Some((_, record)) = reading.next(&mut self.system)? else { break None };
            // An epoch's end is no write's to do: an epoch commit is replayed as the epoch's (K4d).
            let done: Option<Vec<tree::Done>> = record.ops().map(|op| tree::Done::of(&op)).collect();
            match record.kind {
                Kind::Part => ops.extend(done.ok_or(Error::Replayed { seq })?),
                Kind::Seal { .. } => {}
                Kind::Commit { seq: said, content } if said == seq => {
                    ops.extend(done.ok_or(Error::Replayed { seq })?);
                    break Some((content, record.durable));
                }
                _ => break None,
            }
        };
        let (end, chain) = reading.end();
        let Some((content, carried)) = found else {
            // Nothing whole is there: what is, is written over by the next append, and zeroed with what follows it,
            // since nothing says where what the dead writer cut short ends.
            let _ = self.journal.zero_past(&mut self.system, copy.tail);
            self.lock.clear();
            return Ok(());
        };
        // The dead writer's commit is this process's to make, and holds back what any commit does.
        self.look(copy.committed)?;
        // What its record names is held out with the leases, as replay holds it out: a load inside the dead writer's
        // write leased nothing, and what it filled is free by the commit followed (`linking.rs`).
        let size = self.tree.store().page_size() as u64;
        let named = ops.iter().flat_map(|done| tree::named(done, size));
        let kept: Vec<Extent> = self.lock.leases().map(|(_, _, extent)| extent).chain(named).collect();
        self.tree.hold_out(&kept)?;
        self.tree.begin_as(seq)?;
        for done in &ops {
            if let Err(refused) = self.tree.apply(&done.op()) {
                self.tree.abort()?;
                return Err(Error::Tree(refused));
            }
        }
        if let Err(refused) = self.tree.commit() {
            self.tree.abort()?;
            return Err(Error::Tree(refused));
        }
        if self.tree.content(At::Newest)? != content {
            self.lock.poison();
            return Err(Error::Replayed { seq });
        }
        self.journal.at(end, chain);
        self.publish(seq, content, carried);
        Ok(())
    }
}

/// The writer lock, held while something is run under it. If that unwinds, its caller's code or the kernel's own,
/// the write that is open is let go of and the lock with it, so that a caller that catches the panic has not left
/// every writer of the database waiting. The in-progress word stays as it is: what was under way is mended by the
/// next writer, this process's or another's, as a dead writer's is.
struct Locked<'h, S: System> {
    hold: &'h mut Hold<S>,
    unwinding: bool,
}

impl<S: System> Drop for Locked<'_, S> {
    fn drop(&mut self) {
        if self.unwinding {
            // A sync of what a load inside the write filled that failed ends the session whatever came after it.
            if self.hold.tree.sync_failed() {
                self.hold.lock.poison();
            }
            self.hold.tree.abandon();
            self.hold.open = None;
            // What it did to the file before it unwound is not known: the next take asks (W11).
            self.hold.takes_took = None;
            let _ = self.hold.let_go_of_the_writer_lock();
        }
    }
}

/// A look to vouch ([`Hold::look_to_vouch`]): once it is counted among those that wait behind a vouch, it is taken out
/// of the count however the look ends, as it unwinds too, so that a caller that catches the panic does not leave
/// every mark after it waking for nobody.
struct Looking<'h, S: System> {
    hold: &'h mut Hold<S>,
    waiting: bool,
}

impl<S: System> Looking<'_, S> {
    fn look(&mut self) {
        let hold = &mut *self.hold;
        let mut since = None;
        while hold.vouch_wanted() {
            let wake = hold.lock.wake();
            match hold.system.lock(Lock::Writer, How::Exclusive, false) {
                Ok(true) => {
                    hold.vouch_looks[1] += 1;
                    let _ = hold.vouch();
                    break;
                }
                Ok(false) => hold.vouch_looks[2] += 1,
                Err(_) => break,
            }
            if hold.lock.holder() != Some(Holder::Vouch) {
                break;
            }
            if !self.waiting {
                // Counted before the two words are read again to wait by: a mark after them wakes it, and one
                // before them is read (`LockFile::mark`). So the try and the reads are made once more first.
                hold.lock.begin_waiting();
                self.waiting = true;
                continue;
            }
            let now = hold.system.now();
            if now.saturating_sub(*since.get_or_insert(now)) >= GIVE_UP {
                break;
            }
            hold.vouched_waits += 1;
            if hold.system.wait(WAKE, wake, LOOK).is_err() {
                break;
            }
        }
    }
}

impl<S: System> Drop for Looking<'_, S> {
    fn drop(&mut self) {
        if self.waiting {
            self.hold.lock.end_waiting();
        }
    }
}

/// The sync lock, held while a sync is run under it: if that unwinds, it is let go, so that a caller that catches the
/// panic has not left every waiter for durability trying it.
struct SyncLocked<'h, S: System> {
    hold: &'h mut Hold<S>,
    unwinding: bool,
}

impl<S: System> Drop for SyncLocked<'_, S> {
    fn drop(&mut self) {
        if self.unwinding {
            let _ = self.hold.let_go_of_the_sync_lock();
        }
    }
}

/// Whether the stamps say a commit after `since` may have changed what `read` holds: each range of each tree it read,
/// by the tree's pages, a tree not there by its name's entry; and each name it read whose tree's keys it did not, and
/// each range of names, by the catalog's pages.
fn changed_by_stamps<F: File>(tree: &mut Db<F>, read: &tracked::Ranges, since: Seq) -> Result<bool, Error> {
    let trees: Vec<&[u8]> = read.of_trees().map(|(name, _)| name).collect();
    for (name, ranges) in read.of_trees() {
        for range in ranges {
            if tree.changed_since(At::Newest, name, range, since)? {
                return Ok(true);
            }
        }
    }
    for names in read.of_catalog() {
        // A tree whose keys were read is answered by them: its root says when it was made, swapped or named again,
        // and its name's entry, which every commit that changes it writes, would be changed by any key.
        if let (Bound::Included(name), Bound::Included(end)) = names
            && name == end
            && trees.contains(&name.as_slice())
        {
            continue;
        }
        if tree.names_changed_since(At::Newest, names, since)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A database opened without its lock file, which writes nothing (`docs/design.md`, Read-only media; the model is
/// `models::read_only`). It asks the system for the data file, the journal's segments and each segment that is
/// there, and of those it only reads: it makes nothing, takes no lock and no slot, and syncs nothing, so it opens a
/// database on a file system mounted read-only.
///
/// It reads the journal as a recovery does first (`found`), stands on the newest checkpoint whose tree verifies,
/// or the one before it, and replays every whole transaction past it into a write held in memory
/// ([`Db::begin_in_memory`]), each held to the content hash its record carries: so it sees every commit the
/// journal holds, each one answered durable among them, whether the writer closed or was killed. What it reads of
/// the data file is its checkpoint's tree, and every commit past that is in memory. It is read at
/// [`At::Writing`].
///
/// It holds nothing a writer through another mount can see, so the pages it reads are kept from reuse only while
/// its checkpoint is the newest or the one before, by the writer's own rules. Each read ends by reading the
/// journal's checkpoints again: if its own is neither, the read expired, whatever it read or was refused; if it is
/// one of them, what the read was refused is the database's, damage among it.
///
/// What it read of the journal is kept, and a check reads on from where the last reading ended, folding only what
/// each record is (D2b): it reads again the record that ended that reading, and the journal is read again from the
/// oldest segment kept only where that record is not there as it was read.
pub struct Unlocked<S: System> {
    system: S,
    database: Database,
    segment: u64,
    /// The checkpoint it stands on: none for a database with none, whose journal it read from its first record.
    on: Seq,
    /// The newest commit it replayed, or its checkpoint's: the commit it reads.
    seq: Seq,
    db: Db<S::File>,
    /// The journal as it read it, and where the last reading ended and the chain hash there.
    journal: Journal<S::File>,
    tail: (Place, Option<Hash128>),
    /// What the records read say of the checkpoints.
    folded: Folded,
    /// The bytes read of the journal by readings of it given up for one from the oldest segment kept.
    read_before: u64,
}

impl<S: System> fmt::Debug for Unlocked<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Unlocked").field("on", &self.on).finish_non_exhaustive()
    }
}

impl<S: System> Unlocked<S> {
    /// Open `database`, with segments of `segment` bytes, writing nothing.
    ///
    /// # Errors
    ///
    /// [`Error::NoCheckpoint`] if no checkpoint the journal records verifies and the journal does not begin at its
    /// first record; [`Error::Replayed`] if a commit replayed does not come to its record's content hash; and what
    /// the system or the file refuses.
    pub fn open(mut system: S, database: Database, segment: u64) -> Result<Unlocked<S>, Error> {
        let Found { journal, begins, read, tail, checkpoints, before, .. } =
            found(&mut system, database, segment, None)?;
        let mut folded = Folded::default();
        read.iter().for_each(|record| folded.fold(record.kind, record.durable, record.end));
        debug_assert_eq!(
            folded.newest(),
            (checkpoints.first().map_or(Seq::NONE, |(seq, _)| *seq), before),
            "the records folded one at a time say what the whole reading does"
        );
        let store = Rc::new(Store::reading(system.data()?).map_err(tree::Error::Store)?);
        // Each, newest first, as a recovery takes them: all but the newest verified whole.
        let mut taken = None;
        for (at, (seq, kind)) in checkpoints.iter().enumerate() {
            let Kind::Checkpoint { root, .. } = *kind else { unreachable!("it is a checkpoint's record") };
            let since = if at == 0 { before } else { Seq::NONE };
            let mut tree = Db::shared(Rc::clone(&store));
            if tree.follow_root(*seq, root.map(|(child, levels)| (child.page, levels))).is_ok()
                && tree.verify(since).is_ok()
            {
                taken = Some((tree, *seq));
                break;
            }
        }
        let (mut tree, on) = match taken {
            Some(taken) => taken,
            None if begins == Place::head(0) => {
                let mut tree = Db::shared(store);
                tree.follow_root(Seq::NONE, None)?;
                (tree, Seq::NONE)
            }
            None => return Err(Error::NoCheckpoint),
        };
        tree.begin_in_memory(on)?;
        let mut newest = on;
        // A transaction's parts, read before its commit record: its operations are theirs and then the commit's.
        let mut parts: Vec<tree::Done> = Vec::new();
        for record in &read {
            let (seq, content) = match record.kind {
                Kind::Part => {
                    parts.extend(record.ops.iter().cloned());
                    continue;
                }
                Kind::Commit { seq, content } => (seq, content),
                Kind::Seal { .. } => continue,
                _ => {
                    parts.clear();
                    continue;
                }
            };
            let before = core::mem::take(&mut parts);
            if seq <= on {
                continue;
            }
            tree.go_on_as(seq)?;
            for done in before.iter().chain(&record.ops) {
                tree.apply(&done.op())?;
            }
            if tree.content(At::Writing)? != content {
                return Err(Error::Replayed { seq });
            }
            newest = seq;
        }
        Ok(Unlocked { system, database, segment, on, seq: newest, db: tree, journal, tail, folded, read_before: 0 })
    }

    /// The checkpoint it stands on.
    #[must_use]
    pub fn on(&self) -> Seq {
        self.on
    }

    /// The commit it reads: the newest the journal held whole when it opened.
    #[must_use]
    pub fn seq(&self) -> Seq {
        self.seq
    }

    /// Read: `read` is given the tree, to read at [`At::Writing`], and what it answers is answered once the
    /// journal's checkpoints, read again, still have the one it stands on as the newest or the one before.
    ///
    /// # Errors
    ///
    /// [`Error::Expired`] if they do not, whatever `read` answered; what `read` refuses; and what the system
    /// refuses of reading the journal again.
    pub fn read<T>(&mut self, read: impl FnOnce(&mut Db<S::File>) -> Result<T, tree::Error>) -> Result<T, Error> {
        let answer = read(&mut self.db);
        self.check()?;
        Ok(answer?)
    }

    /// How many bytes of the journal it has read, its open's reading among them.
    #[must_use]
    pub fn journal_read(&self) -> u64 {
        self.read_before + self.journal.copied()
    }

    /// Whether the checkpoint it stands on is still the newest the journal records or the one before it.
    fn check(&mut self) -> Result<(), Error> {
        let (newest, before) = match self.read_on()? {
            Some(Some(newest)) => newest,
            Some(None) => return Err(Error::Expired),
            None => self.read_again()?,
        };
        // Held to the journal read again from the oldest segment kept, wherever that reading ends where this one did.
        #[cfg(debug_assertions)]
        {
            let Found { tail, checkpoints, before: held, .. } =
                found(&mut self.system, self.database, self.segment, None)?;
            if tail == self.tail {
                let read_again = (checkpoints.first().map_or(Seq::NONE, |(seq, _)| *seq), held);
                assert_eq!((newest, before), read_again, "read on, the journal says what it does read again");
            }
        }
        match self.on == newest || self.on == before {
            true => Ok(()),
            false => Err(Error::Expired),
        }
    }

    /// Read on from where the last reading ended, and fold what was appended since: the newest checkpoint and what is
    /// held before it, as the records then say.
    ///
    /// What lies between the place the records read vouch was synced and where the last reading ended is read again
    /// first, and has to come to that place with the chain hash it had: a record's own chain hash says what lay before
    /// it when it was appended, not that it still does, since a crash or a failed write-back can lose an unsynced
    /// sector and keep a later one. None, if it does not, or nothing read vouches for a place: the journal is read
    /// again. None inside, if the reading on comes to a segment that is gone: only a trim deletes one, and one past
    /// where it read was trimmed only once a checkpoint committed after the open was held before the newest, so its
    /// own is neither.
    fn read_on(&mut self) -> Result<Option<Option<(Seq, Seq)>>, Error> {
        let (tail, chain) = self.tail;
        let Some(from) = self.folded.vouched() else { return Ok(None) };
        // From the place vouched for, the first record is taken on its own checksum: the chain hash at the tail holds
        // it and every record after.
        let mut past = from == tail;
        self.journal.at(from, if past { chain } else { None });
        let mut reading = self.journal.read();
        let (mut ended, mut records) = (self.tail, Vec::new());
        while let Some((_, record)) = reading.next(&mut self.system)? {
            let (kind, durable, held) = (record.kind, record.durable, Some(record.chain()) == chain);
            let end = reading.end();
            if !past {
                match end.0.cmp(&tail) {
                    core::cmp::Ordering::Less => continue,
                    core::cmp::Ordering::Equal if held => {
                        past = true;
                        continue;
                    }
                    _ => return Ok(None),
                }
            }
            if !matches!(kind, Kind::Part | Kind::Seal { .. }) {
                ended = end;
                records.push((kind, durable, end.0));
            }
        }
        if !past {
            return Ok(None);
        }
        let end = reading.end().0;
        if end == Place::head(end.segment) && !self.journal.holds(end.segment) {
            return Ok(Some(None));
        }
        records.into_iter().for_each(|(kind, durable, end)| self.folded.fold(kind, durable, end));
        self.tail = ended;
        Ok(Some(Some(self.folded.newest())))
    }

    /// Read the journal again from the oldest segment kept, as the open did: the newest checkpoint and what is held
    /// before it.
    fn read_again(&mut self) -> Result<(Seq, Seq), Error> {
        let Found { journal, read, tail, .. } = found(&mut self.system, self.database, self.segment, None)?;
        self.read_before += self.journal.copied();
        let mut folded = Folded::default();
        read.iter().for_each(|record| folded.fold(record.kind, record.durable, record.end));
        (self.journal, self.tail, self.folded) = (journal, tail, folded);
        Ok(self.folded.newest())
    }
}

/// A read of one snapshot, by a slot of its process's own: what it reads is held to that snapshot, and each read
/// ends by checking that the slot still holds it and the session is the one it attached under. It ends when it is
/// dropped, which empties the slot.
pub struct Reader<S: System> {
    slots: Rc<S::Shared>,
    at: usize,
    lock: Rc<LockFile<S::Shared>>,
    generation: u64,
    /// What the slot holds.
    held: Seq,
    /// The commit the root it read is of, which is no older than what the slot holds.
    seq: Seq,
    db: Option<Db<S::File>>,
    /// Where its tree is left when it ends, for its hold's next reader.
    left: Rc<RefCell<Option<Left<S::File>>>>,
}

/// The tree a reader left when it ended, for the next reader of its hold to begin with (R7, R12).
///
/// Its pages are the next reader's whatever commit that one is of: a page kept is used only where it is the child
/// its parent has. The tree itself, its root and what was found in its catalog, is the next reader's only where
/// that one's slot holds the very commit the tree is of. A commit is one tree, under one attachment a number is one
/// commit, and a slot that holds a commit keeps every page of it, so nothing is read to begin there. It is said to
/// be of a commit only where that commit was said committed when its root was read: a root is named before its
/// commit is said, and a tree read in between is of a commit no slot held.
struct Left<F: File> {
    /// The attachment the reader read under.
    attached: u64,
    /// The commit the tree is of, if the reader's slot held that very commit.
    of: Option<Seq>,
    db: Db<F>,
}

impl<S: System> fmt::Debug for Reader<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reader").field("held", &self.held).field("seq", &self.seq).finish_non_exhaustive()
    }
}

impl<S: System> Reader<S> {
    /// The commit the snapshot is of: the stamp of the root it read. What it lets out it lets out once this is
    /// durable ([`Hold::durable`]), not once the number its slot holds is, which may be older.
    #[must_use]
    pub fn seq(&self) -> Seq {
        self.seq
    }

    /// The number its slot holds, which keeps the snapshot from being reused.
    #[must_use]
    pub fn held(&self) -> Seq {
        self.held
    }

    /// Read the snapshot: `read` is given its tree at [`At::Newest`], and what it answers is answered once the slot
    /// is found still holding the snapshot and the session unchanged. A refusal is answered as expiry if the slot
    /// says so, since a reader whose pages were reused may find anything in them.
    ///
    /// # Errors
    ///
    /// [`Error::Expired`], and what `read` refuses.
    pub fn read<T>(&mut self, read: impl FnOnce(&mut Db<S::File>) -> Result<T, tree::Error>) -> Result<T, Error> {
        let db = self.db.as_mut().expect("a reader is handed out with its tree");
        let answer = read(db);
        self.check()?;
        Ok(answer?)
    }

    /// Whether the slot holds the snapshot still, and the session is the one it attached under.
    fn check(&self) -> Result<(), Error> {
        let generation = self.lock.generation();
        let holding = self.slots.load(2 * self.at) == readers::Slot::Holding(self.held).word();
        match holding && !generation.poisoned && generation.number == self.generation {
            true => Ok(()),
            false => Err(Error::Expired),
        }
    }
}

impl<S: System> Drop for Reader<S> {
    fn drop(&mut self) {
        if let Some(db) = self.db.take() {
            let of = (self.seq == self.held).then_some(self.seq);
            *self.left.borrow_mut() = Some(Left { attached: self.generation, of, db });
        }
        self.slots.store(2 * self.at, readers::Slot::Empty.word());
    }
}
