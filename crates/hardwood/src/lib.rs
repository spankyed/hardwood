//! The door: a database in a directory, written in commits of nested units, read by snapshots, and durable when a
//! caller asks. `docs/design.md` (The door as stage 2 has it) says what it is for; this is the code.
//!
//! ```no_run
//! # fn main() -> Result<(), hardwood::Error> {
//! let db = hardwood::Db::open("a-database")?;
//! let ((), commit) = db.write(|tx| {
//!     tx.put(b"notes", b"a", b"first")?;
//!     // A nested unit: undone if it fails, and the write goes on.
//!     let _ = tx.unit(|tx| -> Result<(), hardwood::Error> {
//!         tx.put(b"notes", b"b", b"second")?;
//!         Err(hardwood::Error::Reserved)
//!     });
//!     Ok::<_, hardwood::Error>(())
//! })?;
//! let (notes, seq) = db.read(|snap| snap.count(b"notes"))?;
//! assert_eq!(notes, 1);
//! // Let out what was read once what it read is durable.
//! db.wait_durable(seq)?;
//! # let _ = commit;
//! # Ok(())
//! # }
//! ```
//!
//! A database is one thread's (`docs/plan.md`, Owed).

#![cfg(any(unix, windows))]

use std::cell::{Cell, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt;
use std::ops::{Bound, ControlFlow};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

use hardwood_format::Malformed;
use hardwood_format::file::{Database, Header};
use hardwood_format::leaf::{Limits, Spill};
pub use hardwood_format::seq::Seq;
pub use hardwood_kernel::commit::Durability;
use hardwood_kernel::commit::{self, Hold, Lease, Reader, Unlocked};
use hardwood_kernel::journal::SEGMENT;
use hardwood_kernel::store;
use hardwood_kernel::system::Fault;
pub use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::{self, At, Db as Tree};
use hardwood_sys::{Directory, Handle};

/// Why something was not done: a variant for each refusal a caller acts on, and [`Error::Other`] for the rest, which
/// says what it was and is not matched further. More may be added.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A tree's name begins with a zero byte, which is the kernel's own.
    Reserved,
    /// A feed consumer's cursor is not where it was read: a recovery lost it, with what was derived beside it, or
    /// another of the same consumer moved it. The write is given up, and the consumer reads again from the cursor
    /// there is.
    CursorMoved,
    /// A feed consumer's cursor would be put at a commit that is not of the history the write builds on: a recovery
    /// lost it, or it is not made. The write is given up, and the consumer reads again from the cursor there is.
    NotInHistory {
        /// Which.
        seq: Seq,
    },
    /// A commit whose outcome is unknown: its record may or may not be in the journal, and the session ended. Whether
    /// it was made is answered once the session is recovered, by asking whether it is durable ([`Db::durable`]).
    Unknown,
    /// Every lease is taken, by values staged and trees loaded aside and not yet linked or planted: one is to be
    /// linked, planted or let go first.
    NoLease,
    /// A write did an operation no record of the journal holds. Nothing was committed.
    TooLarge,
    /// A tree is already there under the name a tree was to be made or planted at.
    TreeThere,
    /// A row given to a load is not past the last one given, and nothing of it is taken; or a key of those asked
    /// for together is before the one given before it, and none is answered.
    OutOfOrder,
    /// The snapshot a read or a unit was of has expired: a writer or a recovery took its slot back. The unit is
    /// ended, and the caller begins again.
    Expired,
    /// The session failed and the door could not recover it, after trying: the database is to be opened again.
    Poisoned,
    /// The file is not a data file of hardwood's: an open makes nothing over it.
    NotHardwood,
    /// The file is a data file of a version this build does not read.
    UnknownVersion {
        /// Its version.
        version: u32,
    },
    /// The file is hardwood's and is not whole: a page cut short or not what its parent says, a checksum that is
    /// not of its bytes, a length that is not of whole pages. Nothing more is read from it. Its text says what was
    /// found: which page, and what was wrong with it.
    Damaged(Refused),
    /// The file has no room to grow: the system has none left for it, or it would pass the most pages a page number
    /// reaches. The caller frees room or writes less.
    Full,
    /// The system refused, as its error says.
    Io(std::io::ErrorKind),
    /// What else the kernel refused, which a caller does not tell apart: what it was is in its text.
    Other(Refused),
    /// A staged value given more bytes than it was staged with, or sealed with fewer. Nothing of the call is done.
    Length {
        /// How long it was staged as.
        staged: u64,
        /// How many bytes it would have, or has.
        written: u64,
    },
    /// A unit's first write found that a commit since its snapshot changed what it read ([`Db::begin`]). The unit is
    /// given up, and the caller begins again.
    Changed,
    /// A write would begin while a unit of this database holds the writer: it would wait on a lock its own thread
    /// holds. Nothing of the call is done.
    WriteOpen,
    /// The database was made with [`Options::test_no_sync`] and is opened without it, or the other way: whether a
    /// database syncs is chosen when it is made. Nothing of it was read but its data file's header, and nothing
    /// written.
    TestNoSync {
        /// Whether the database was made to sync.
        file_syncs: bool,
    },
    /// A page size no database is made with ([`Options::page_size`]): a power of two from 4 to 64 KiB is. Nothing was
    /// made or opened.
    PageSize {
        /// The size asked for.
        bytes: u32,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Reserved => write!(f, "a tree's name begins with a zero byte, which is the kernel's own"),
            Error::CursorMoved => write!(f, "a consumer's cursor is not where it was read"),
            Error::NotInHistory { seq } => write!(f, "commit {seq:?} is not of the history the write builds on"),
            Error::Unknown => write!(f, "the commit's outcome is unknown until the session is recovered"),
            Error::NoLease => write!(f, "every lease is taken"),
            Error::TooLarge => write!(f, "an operation no record holds"),
            Error::TreeThere => write!(f, "a tree is already there under that name"),
            Error::OutOfOrder => write!(f, "a row or a key out of order after the one given before it"),
            Error::Expired => write!(f, "the snapshot expired"),
            Error::Poisoned => write!(f, "the session failed and could not be recovered"),
            Error::NotHardwood => write!(f, "the file is not a data file of hardwood's"),
            Error::UnknownVersion { version } => {
                write!(f, "the file is of version {version}, which this build does not read")
            }
            Error::Damaged(found) => write!(f, "the file is damaged: {found}"),
            Error::Full => write!(f, "the file has no room to grow"),
            Error::Io(kind) => write!(f, "{kind}"),
            Error::Other(refused) => write!(f, "{refused}"),
            Error::Length { staged, written } => write!(f, "a value staged as {staged} bytes would have {written}"),
            Error::Changed => write!(f, "a commit since the unit's snapshot changed what it read"),
            Error::WriteOpen => write!(f, "a unit of this database holds the writer"),
            Error::TestNoSync { file_syncs: true } => {
                write!(f, "the database was made to sync, and is opened with test_no_sync")
            }
            Error::TestNoSync { file_syncs: false } => {
                write!(f, "the database was made with test_no_sync, and is opened without it")
            }
            Error::PageSize { bytes } => {
                write!(f, "no database is made with pages of {bytes} bytes: a power of two from 4 to 64 KiB is")
            }
        }
    }
}

impl std::error::Error for Error {}

/// What the kernel said, held for its text: what it refused that the door's [`Error`] does not tell apart, or what it
/// found damaged. The kernel's own errors are not the door's, so a variant the kernel adds is not one of the door's.
#[derive(Clone, PartialEq, Eq)]
pub struct Refused(commit::Error);

impl fmt::Debug for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<tree::Error> for Error {
    fn from(error: tree::Error) -> Error {
        match error {
            tree::Error::CursorMoved => Error::CursorMoved,
            tree::Error::NotInHistory { seq } => Error::NotInHistory { seq },
            tree::Error::WriteOpen => Error::WriteOpen,
            tree::Error::TreeThere => Error::TreeThere,
            tree::Error::OutOfOrder => Error::OutOfOrder,
            tree::Error::Store(store) => stored(store),
            error => Error::Other(Refused(commit::Error::Tree(error))),
        }
    }
}

/// What the page store refused, as the door has it: what an open found, a file damaged, or the system.
fn stored(error: store::Error) -> Error {
    match error {
        store::Error::NotADatabase(Malformed::NotADataFile) => Error::NotHardwood,
        store::Error::NotADatabase(Malformed::UnknownVersion(version)) => Error::UnknownVersion { version },
        found @ (store::Error::NotADatabase(_)
        | store::Error::Ragged { .. }
        | store::Error::Damaged { .. }
        | store::Error::NotTheChild { .. }
        | store::Error::Poisoned) => Error::Damaged(Refused(commit::Error::Tree(tree::Error::Store(found)))),
        store::Error::System(fault) => faulted(fault),
        store::Error::TestNoSync { file_syncs } => Error::TestNoSync { file_syncs },
        error => Error::Other(Refused(commit::Error::Tree(tree::Error::Store(error)))),
    }
}

/// What the system refused, as the door has it: an error of the system's by its kind.
fn faulted(fault: Fault) -> Error {
    match fault {
        Fault::Io(code) => Error::Io(std::io::Error::from_raw_os_error(code).kind()),
        Fault::Full => Error::Full,
        fault => Error::Other(Refused(commit::Error::System(fault))),
    }
}

impl From<commit::Error> for Error {
    fn from(error: commit::Error) -> Error {
        match error {
            commit::Error::Tree(error) => error.into(),
            commit::Error::System(fault) => faulted(fault),
            commit::Error::Unknown => Error::Unknown,
            commit::Error::NoLease => Error::NoLease,
            commit::Error::TooLarge => Error::TooLarge,
            commit::Error::Expired => Error::Expired,
            commit::Error::Poisoned => Error::Poisoned,
            commit::Error::Changed => Error::Changed,
            error => Error::Other(Refused(error)),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Error {
        Error::Io(error.kind())
    }
}

/// A commit, by its number.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Commit {
    /// Its sequence number.
    pub seq: Seq,
}

/// A key and the value under it.
pub type Row = (Vec<u8>, Vec<u8>);

/// Every range of keys there is.
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn named(tree: &[u8]) -> Result<(), Error> {
    if tree.first() == Some(&0) { Err(Error::Reserved) } else { Ok(()) }
}

// The reads a snapshot and a write both have, of the tree as `at` has it: a tree that is not there reads as empty.

fn get(db: &mut Tree<Handle>, at: At, tree: &[u8], key: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    named(tree)?;
    match db.get(at, tree, key) {
        Err(tree::Error::NoSuchTree) => Ok(None),
        got => Ok(got?),
    }
}

fn scan(
    db: &mut Tree<Handle>,
    at: At,
    tree: &[u8],
    range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
    reverse: bool,
    limit: usize,
) -> Result<Vec<Row>, Error> {
    named(tree)?;
    match db.scan(at, tree, range, reverse, limit) {
        Err(tree::Error::NoSuchTree) => Ok(Vec::new()),
        rows => Ok(rows?),
    }
}

fn get_with<T>(
    db: &mut Tree<Handle>,
    at: At,
    tree: &[u8],
    key: &[u8],
    with: impl FnOnce(&[u8]) -> T,
) -> Result<Option<T>, Error> {
    named(tree)?;
    Ok(db.get_with(at, tree, key, with)?)
}

fn get_many_with<K: AsRef<[u8]>>(
    db: &mut Tree<Handle>,
    at: At,
    tree: &[u8],
    keys: &[K],
    mut each: impl FnMut(usize, Option<&[u8]>),
) -> Result<(), Error> {
    named(tree)?;
    Ok(db.get_many_with(at, tree, keys, &mut each)?)
}

fn scan_with<B>(
    db: &mut Tree<Handle>,
    at: At,
    tree: &[u8],
    range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
    reverse: bool,
    mut each: impl FnMut(&[u8], &[u8]) -> ControlFlow<B>,
) -> Result<Option<B>, Error> {
    named(tree)?;
    let mut broke = None;
    db.scan_with(at, tree, range, reverse, &mut |key, value| match each(key, value) {
        ControlFlow::Continue(()) => true,
        ControlFlow::Break(with) => {
            broke = Some(with);
            false
        }
    })?;
    Ok(broke)
}

fn count_in(
    db: &mut Tree<Handle>,
    at: At,
    tree: &[u8],
    range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
) -> Result<u64, Error> {
    named(tree)?;
    match db.count(at, tree, range) {
        Err(tree::Error::NoSuchTree) => Ok(0),
        count => Ok(count?),
    }
}

fn rank(db: &mut Tree<Handle>, at: At, tree: &[u8], key: &[u8]) -> Result<u64, Error> {
    named(tree)?;
    match db.rank(at, tree, key) {
        Err(tree::Error::NoSuchTree) => Ok(0),
        rank => Ok(rank?),
    }
}

fn select(db: &mut Tree<Handle>, at: At, tree: &[u8], n: u64) -> Result<Option<Row>, Error> {
    named(tree)?;
    match db.select(at, tree, n) {
        Err(tree::Error::NoSuchTree) => Ok(None),
        row => Ok(row?),
    }
}

/// The write that is open, as the closure given to [`Db::write`] has it.
pub struct Tx<'w> {
    tree: &'w mut Tree<Handle>,
}

impl Tx<'_> {
    /// Put `value` under `key` in `tree`, made if it is not there, and say whether a value was there. A value of any
    /// length is put: one longer than a journal record holds (about 1 MiB) is written now into pages of the write's
    /// own, synced and read back, and its commit's record names where it lies, as a staged value's does ([`Tx::link`]),
    /// leasing nothing. A sync that fails then ends the session, as any failed sync of the data file does: the write
    /// is refused [`Error::Poisoned`] whatever its closure answers.
    ///
    /// # Errors
    ///
    /// [`Error::Reserved`], and what the tree refuses.
    pub fn put(&mut self, tree: &[u8], key: &[u8], value: &[u8]) -> Result<bool, Error> {
        named(tree)?;
        Ok(self.tree.put(tree, key, value)?)
    }

    /// Take away what is under `key` in `tree`, and say whether something was.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn delete(&mut self, tree: &[u8], key: &[u8]) -> Result<bool, Error> {
        named(tree)?;
        Ok(self.tree.delete(tree, key)?)
    }

    /// Add `bytes` to the end of what is under `key` in `tree`, put as they are if nothing is, and say whether
    /// something was. A value longer than a cell is not written again: what is added is written with the value's last
    /// page, and now and then some of the pages added before it (`docs/design.md`, Values). Bytes of any length are
    /// added: more than a journal record holds are added a record's worth at a time, in this write.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`]; and the tree refuses a value that is not what its hash says.
    pub fn append(&mut self, tree: &[u8], key: &[u8], bytes: &[u8]) -> Result<bool, Error> {
        named(tree)?;
        Ok(self.tree.append(tree, key, bytes)?)
    }

    /// Put the value `sealed` holds under `key` in `tree`, made if it is not there, and say whether a value was there:
    /// its pages are not written again, and the commit that links them ends their lease. One sealed value is linked
    /// once: linked twice, by one write or two, the commit is refused.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`]. The commit is refused with [`Error::Other`] if the value was linked before.
    pub fn link(&mut self, tree: &[u8], key: &[u8], sealed: &Sealed) -> Result<bool, Error> {
        named(tree)?;
        match &sealed.value {
            Kept::Here(bytes) => Ok(self.tree.put(tree, key, bytes)?),
            Kept::There(spill) => Ok(self.tree.link(tree, key, *spill)?),
        }
    }

    /// Begin to build a tree aside inside this write, to be planted by it ([`Tx::plant`]): how a restore of many trees is
    /// written in its one commit. Its pages are the write's own, as those it writes for a put are, in extents of 1 MiB
    /// or more taken from what is free, the lowest first, or past the end of the file; it leases none, so however many
    /// trees the write loads it holds no lease for them, where one built outside a write ([`Db::load`]) leases as it
    /// grows. Other writes wait for this one while it loads, as for any write. Sealed, it is synced and read back. What
    /// of it no plant this write commits names is free once the write is committed or given up.
    pub fn load(&mut self) -> TxLoading<'_> {
        let load = self.tree.load_inside(tree::Layout::default()).expect("a write is open, and the layout is sound");
        TxLoading { tree: self.tree, load }
    }

    /// Make `tree` of what was built aside ([`Db::load`], [`Tx::load`]), where no tree has the name: its pages are not
    /// written again, and the commit that plants them ends their leases, if they have any. A load of no rows makes the
    /// tree empty. One load is planted once: planted twice, by one write or two, the commit is refused; and so is one
    /// built inside another write. A tree there is taken away first ([`Tx::drop_tree`]), in the same write, to be put
    /// in its place.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`], and [`Error::TreeThere`] if a tree has the name. The commit is refused
    /// with [`Error::Other`] if the load was planted before, or built inside another write.
    pub fn plant(&mut self, tree: &[u8], loaded: &Loaded) -> Result<(), Error> {
        named(tree)?;
        match &loaded.planted {
            Some(planted) => Ok(self.tree.plant(tree, planted)?),
            None => Ok(self.tree.create_tree(tree, tree::Layout::default())?),
        }
    }

    /// Take `tree` away, with everything in it, and say whether it was there. What it holds is read and given back by
    /// commits after this one, a little at a time.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn drop_tree(&mut self, tree: &[u8]) -> Result<bool, Error> {
        named(tree)?;
        Ok(self.tree.drop_tree(tree)?)
    }

    /// Say that this write changes how what it writes is stored and not what it means: a fold or a merge of an index
    /// (`docs/design.md`, Maintenance commits). Its commit is told so by [`Db::changes`] ([`Ranges::maintains`]), with
    /// every range it changed, and a watch of what the index answers may pass it over. Nothing holds the write to it:
    /// what earns it is that the index rebuilt aside answers the same.
    ///
    /// # Errors
    ///
    /// None the caller can cause.
    pub fn maintains(&mut self) -> Result<(), Error> {
        Ok(self.tree.maintains()?)
    }

    /// Take away every key of `tree` in `range`, and say how many there were.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn delete_range(&mut self, tree: &[u8], range: &(Bound<Vec<u8>>, Bound<Vec<u8>>)) -> Result<u64, Error> {
        named(tree)?;
        Ok(self.tree.delete_range(tree, range)?)
    }

    /// What is under `key` in `tree`, as the write has it.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn get(&mut self, tree: &[u8], key: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        get(self.tree, At::Writing, tree, key)
    }

    /// The rows of `tree` in `range`, as the write has them, in order or the reverse, at most `limit` of them: what
    /// a feed consumer told it is behind rebuilds from, in the write that stores its cursor.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn scan(
        &mut self,
        tree: &[u8],
        range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
        reverse: bool,
        limit: usize,
    ) -> Result<Vec<Row>, Error> {
        scan(self.tree, At::Writing, tree, range, reverse, limit)
    }

    /// [`Tx::get`], with what is under `key` given to `with` as it lies and not copied out: as [`Snap::get_with`].
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn get_with<T>(&mut self, tree: &[u8], key: &[u8], with: impl FnOnce(&[u8]) -> T) -> Result<Option<T>, Error> {
        get_with(self.tree, At::Writing, tree, key, with)
    }

    /// What is under each of `keys`, which are in order, as the write has it: as [`Snap::get_many_with`].
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] for a key before the one given before it; and as [`Tx::put`].
    pub fn get_many_with<K: AsRef<[u8]>>(
        &mut self,
        tree: &[u8],
        keys: &[K],
        each: impl FnMut(usize, Option<&[u8]>),
    ) -> Result<(), Error> {
        get_many_with(self.tree, At::Writing, tree, keys, each)
    }

    /// [`Tx::scan`], with each row given to `each` as it lies and not copied out, until `each` breaks: as
    /// [`Snap::scan_with`].
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn scan_with<B>(
        &mut self,
        tree: &[u8],
        range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
        reverse: bool,
        each: impl FnMut(&[u8], &[u8]) -> ControlFlow<B>,
    ) -> Result<Option<B>, Error> {
        scan_with(self.tree, At::Writing, tree, range, reverse, each)
    }

    /// The commit that made `tree`, as the write has it, if it is there: what an index is known by (`docs/design.md`, The
    /// maintainer). It goes with the tree when the tree is named again or swapped; a tree made again after a drop is
    /// another, and one this write made was made by its commit.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn made(&mut self, tree: &[u8]) -> Result<Option<Seq>, Error> {
        named(tree)?;
        Ok(self.tree.made(At::Writing, tree)?)
    }

    /// How many keys `tree` has, as the write has them.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn count(&mut self, tree: &[u8]) -> Result<u64, Error> {
        self.count_in(tree, &ALL)
    }

    /// How many keys of `tree` are in `range`, as the write has them.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn count_in(&mut self, tree: &[u8], range: &(Bound<Vec<u8>>, Bound<Vec<u8>>)) -> Result<u64, Error> {
        count_in(self.tree, At::Writing, tree, range)
    }

    /// How many keys of `tree` are before `key`, as the write has them.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn rank(&mut self, tree: &[u8], key: &[u8]) -> Result<u64, Error> {
        rank(self.tree, At::Writing, tree, key)
    }

    /// The row of `tree` with `n` before it, as the write has them.
    ///
    /// # Errors
    ///
    /// As [`Tx::put`].
    pub fn select(&mut self, tree: &[u8], n: u64) -> Result<Option<Row>, Error> {
        select(self.tree, At::Writing, tree, n)
    }

    /// Move the feed consumer `name`'s cursor from `after`, where it was read ([`Snap::cursor`]), to `seq`, in this
    /// write: in the same commit as what it derived from the commits up to `seq`, so that each is processed once. The
    /// journal after the oldest cursor is kept for it, up to a cap (`docs/design.md`, Retention).
    ///
    /// Refused, the write is to be given up, as an error answered from it does, and the consumer reads its cursor and
    /// the commits after it again: the commits it read before may have been lost by a recovery made under it, and its
    /// own cursor with what it derived.
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`] and [`Error::NotInHistory`], and what the tree refuses.
    pub fn advance(&mut self, name: &[u8], after: Option<Seq>, seq: Seq) -> Result<(), Error> {
        Ok(self.tree.advance(name, after, seq)?)
    }

    /// End the feed consumer `name`'s cursor, at `after` where the consumer read it, in this write: once it commits
    /// the journal is no longer kept for the consumer. An end is a commit like any: one a recovery loses puts the
    /// cursor back, and a consumer that needs the journal let go waits for its end to be durable
    /// ([`Db::wait_durable`]). A consumer of that name that begins again begins with no cursor.
    ///
    /// # Errors
    ///
    /// [`Error::CursorMoved`] if the cursor is elsewhere or there is none, and what the tree refuses.
    pub fn end_cursor(&mut self, name: &[u8], after: Seq) -> Result<(), Error> {
        Ok(self.tree.end_cursor(name, after)?)
    }

    /// Whether the history this write builds on holds commit `seq`: not if a recovery lost it, as one made under
    /// [`Db::write`] may have. A caller that derived what it writes from what it read of `seq` outside the write asks
    /// this inside it, and answers an error if not, which gives the write up; a feed consumer's cursor asks it of
    /// itself ([`Tx::advance`]).
    ///
    /// # Errors
    ///
    /// What the tree refuses.
    pub fn holds(&mut self, seq: Seq) -> Result<bool, Error> {
        Ok(self.tree.holds(seq)?)
    }

    /// The commit this write reads from: the newest as the write began, under the writer lock. A feed consumer
    /// told it is behind ([`Db::changes`] answering nothing) rebuilds from the tree in this write and puts its
    /// cursor here; the newest commit asked before the write may be older than what the write read, and a cursor
    /// put there would have the rebuild processed again, while one put at the newest asked after a rebuild read
    /// outside the write would pass commits unseen (`docs/design.md`, Retention).
    ///
    /// # Errors
    ///
    /// What the tree refuses.
    pub fn reads_from(&self) -> Result<Seq, Error> {
        Ok(self.tree.seq(At::Newest)?)
    }

    /// The number this write commits as, if it commits: given as it began, under the writer lock. A number worked out
    /// from one read before the write is not it: another process may commit between, and at the end of an epoch the
    /// one after has no place, the next epoch's own commit coming before this one. A row that says which commit wrote
    /// it puts this, as a key with [`Seq::to_be_bytes`].
    ///
    /// # Errors
    ///
    /// What the tree refuses.
    pub fn seq(&self) -> Result<Seq, Error> {
        Ok(self.tree.seq(At::Writing)?)
    }

    /// A nested unit: what `unit` does is kept if it answers `Ok`, and undone if it answers `Err`, and the write
    /// goes on either way. Units nest as deep as the caller nests them.
    ///
    /// # Errors
    ///
    /// What `unit` answered, its work undone; and what setting or going back to the mark refuses.
    pub fn unit<T, E: From<Error>>(&mut self, unit: impl FnOnce(&mut Tx<'_>) -> Result<T, E>) -> Result<T, E> {
        let mark = self.tree.savepoint().map_err(|error| E::from(error.into()))?;
        match unit(self) {
            Ok(answer) => {
                self.tree.release(mark).map_err(|error| E::from(error.into()))?;
                Ok(answer)
            }
            Err(failed) => {
                self.tree.rollback(mark).map_err(|error| E::from(error.into()))?;
                Err(failed)
            }
        }
    }
}

/// One snapshot, as the closure given to [`Db::read`] has it: or what a unit reads ([`Unit::read`]), which once it
/// writes is its write.
pub struct Snap<'r> {
    tree: &'r mut Tree<Handle>,
    /// How many pages its tree had read from the file when the closure was given it.
    from: u64,
    /// What it reads: the newest commit its tree has, or the write that is open.
    at: At,
}

impl Snap<'_> {
    /// The commit this snapshot is of: what [`Db::read`] answers with once the closure returns, given inside it. Of a
    /// unit that has written, it reads its write, and this is the number the write commits as if it commits, as
    /// [`Tx::seq`] says: a write that changes nothing commits nothing.
    ///
    /// # Errors
    ///
    /// What the tree refuses.
    pub fn seq(&self) -> Result<Seq, Error> {
        Ok(self.tree.seq(self.at)?)
    }

    /// How many pages this snapshot has read from the file since the closure was given it: a page it had in memory
    /// already is not one. A count, an offset and the row at an offset each read as many as the tree is high, or
    /// fewer; a scan reads every page it passes.
    #[must_use]
    pub fn pages_read(&self) -> u64 {
        self.tree.store().pages_read() - self.from
    }

    /// What is under `key` in `tree`.
    ///
    /// # Errors
    ///
    /// [`Error::Reserved`], and what the tree refuses.
    pub fn get(&mut self, tree: &[u8], key: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        get(self.tree, self.at, tree, key)
    }

    /// The rows of `tree` in `range`, in order or the reverse, at most `limit` of them.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn scan(
        &mut self,
        tree: &[u8],
        range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
        reverse: bool,
        limit: usize,
    ) -> Result<Vec<Row>, Error> {
        scan(self.tree, self.at, tree, range, reverse, limit)
    }

    /// What is under `key` in `tree`, given to `with` where it lies, and what `with` answers of it: none, and `with`
    /// not called, if the key is not there. The bytes are the value's for the length of the call and no longer.
    /// Nothing is copied out for a value that lies in its leaf; one that lies in pages of its own is put together
    /// once, for the call.
    ///
    /// What `with` saw counts only where the read answers `Ok`: a reader whose read is then answered
    /// [`Error::Expired`] may have been given bytes that are no value of its snapshot's.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn get_with<T>(&mut self, tree: &[u8], key: &[u8], with: impl FnOnce(&[u8]) -> T) -> Result<Option<T>, Error> {
        get_with(self.tree, self.at, tree, key, with)
    }

    /// What is under each of `keys` in `tree`, the keys in order: `each` is called once for every key, in their
    /// order, with how many keys come before it in `keys` and what is under it where it lies, as
    /// [`Snap::get_with`] gives it, or none if the key is not there. A key given twice is answered twice.
    ///
    /// The tree is gone down once for all of them: a page that several of the keys are under is gone into once.
    /// It answers what a [`Snap::get_with`] of each key answers, and what `each` saw counts only where the read
    /// answers `Ok`, as there.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] for a key before the one given before it: no key is answered, and the keys are not
    /// sorted. And as [`Snap::get`].
    pub fn get_many_with<K: AsRef<[u8]>>(
        &mut self,
        tree: &[u8],
        keys: &[K],
        each: impl FnMut(usize, Option<&[u8]>),
    ) -> Result<(), Error> {
        get_many_with(self.tree, self.at, tree, keys, each)
    }

    /// The rows of `tree` in `range`, in order or the reverse, each given to `each` where it lies, its key and what
    /// is under it, until `each` breaks or there are no more: what it broke with, or none. The bytes are the row's
    /// for the length of the call and no longer. Nothing is copied out for a row that lies in its leaf; a value
    /// that lies in pages of its own is put together once, for the call.
    ///
    /// What `each` saw counts only where the read answers `Ok`: a reader whose read is then answered
    /// [`Error::Expired`] may have been given bytes that are no row of its snapshot's.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn scan_with<B>(
        &mut self,
        tree: &[u8],
        range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
        reverse: bool,
        each: impl FnMut(&[u8], &[u8]) -> ControlFlow<B>,
    ) -> Result<Option<B>, Error> {
        scan_with(self.tree, self.at, tree, range, reverse, each)
    }

    /// The commit that made `tree`, if it is there: what an index is known by. As [`Tx::made`].
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn made(&mut self, tree: &[u8]) -> Result<Option<Seq>, Error> {
        named(tree)?;
        Ok(self.tree.made(self.at, tree)?)
    }

    /// How many keys `tree` has: a seek, not a walk.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn count(&mut self, tree: &[u8]) -> Result<u64, Error> {
        self.count_in(tree, &ALL)
    }

    /// How many keys of `tree` are in `range`: a seek at each end.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn count_in(&mut self, tree: &[u8], range: &(Bound<Vec<u8>>, Bound<Vec<u8>>)) -> Result<u64, Error> {
        count_in(self.tree, self.at, tree, range)
    }

    /// How many keys of `tree` are before `key`: its offset.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn rank(&mut self, tree: &[u8], key: &[u8]) -> Result<u64, Error> {
        rank(self.tree, self.at, tree, key)
    }

    /// Whether the keys of `tree` in `range` may hold other than they held as of commit `since`, by the stamps:
    /// no only where they cannot. A watch that fell behind the journal asks this of each of its ranges. A tree that
    /// is not there, or holds nothing, is answered by its name, as [`Snap::names_changed_since`] answers one.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn changed_since(
        &mut self,
        tree: &[u8],
        range: &(Bound<Vec<u8>>, Bound<Vec<u8>>),
        since: Seq,
    ) -> Result<bool, Error> {
        named(tree)?;
        Ok(self.tree.changed_since(self.at, tree, range, since)?)
    }

    /// Whether the trees named in `names` may be other than they were as of commit `since`, by the stamps: there or
    /// not, which tree, and what each holds. No only where they cannot. A watch that read names ([`Ranges::of_catalog`]),
    /// listing the trees among them, and fell behind the journal asks this of each range of them.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn names_changed_since(&mut self, names: &(Bound<Vec<u8>>, Bound<Vec<u8>>), since: Seq) -> Result<bool, Error> {
        Ok(self.tree.names_changed_since(self.at, names, since)?)
    }

    /// The feed consumer `name`'s cursor: the last commit it processed, if it has one.
    ///
    /// # Errors
    ///
    /// What the tree refuses.
    pub fn cursor(&mut self, name: &[u8]) -> Result<Option<Seq>, Error> {
        let cursors = self.tree.cursors(self.at)?;
        Ok(cursors.into_iter().find(|(held, _)| held == name).map(|(_, seq)| seq))
    }

    /// The row of `tree` with `n` before it: the row at an offset.
    ///
    /// # Errors
    ///
    /// As [`Snap::get`].
    pub fn select(&mut self, tree: &[u8], n: u64) -> Result<Option<Row>, Error> {
        select(self.tree, self.at, tree, n)
    }
}

/// A unit the caller holds ([`Db::begin`]): one tracked snapshot read without the writer, which becomes a write at its
/// first write, and is committed or given up by the caller. One dropped with neither is given up.
pub struct Unit<'d> {
    db: &'d Db,
    is: Is,
}

/// Where a unit is.
enum Is {
    /// Reading at its snapshot, its reads tracked; and how many marks were set before it wrote, which are marks at
    /// its first write.
    Reading { reader: Box<Reader<Directory>>, marks: usize },
    /// A write, holding the writer.
    Writing,
    /// Committed, given up, or refused.
    Ended,
}

impl fmt::Debug for Unit<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let is = match &self.is {
            Is::Reading { reader, .. } => format!("reading at {:?}", reader.seq()),
            Is::Writing => "writing".to_owned(),
            Is::Ended => "ended".to_owned(),
        };
        f.debug_struct("Unit").field("is", &is).finish_non_exhaustive()
    }
}

impl Unit<'_> {
    /// Read: at the unit's snapshot until it writes, and from then what its write holds, what it wrote included.
    /// Before it writes, each range read is recorded, to be checked at its first write.
    ///
    /// # Errors
    ///
    /// What `read` answered; [`Error::Expired`] if the snapshot expired, and the unit is
    /// then ended; and what the kernel refused.
    pub fn read<T, E: From<Error>>(&mut self, read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>) -> Result<T, E> {
        match &mut self.is {
            Is::Reading { reader, .. } => {
                let mut failed = None;
                let answer = reader.read(|tree| {
                    let from = tree.store().pages_read();
                    read(&mut Snap { tree, from, at: At::Newest }).map_err(|error| {
                        failed = Some(error);
                        tree::Error::NoWrite
                    })
                });
                match answer {
                    Ok(answer) => Ok(answer),
                    // Expired, what it read may be of pages used again, and what the caller made of them is not
                    // answered: the unit is ended, and begun again.
                    Err(commit::Error::Expired) => {
                        self.is = Is::Ended;
                        Err(E::from(Error::Expired))
                    }
                    Err(refused) => Err(failed.unwrap_or_else(|| E::from(refused.into()))),
                }
            }
            Is::Writing => {
                let mut hold = self.db.inner.hold.borrow_mut();
                let tree = hold.tree();
                let from = tree.store().pages_read();
                read(&mut Snap { tree, from, at: At::Writing })
            }
            Is::Ended => Err(E::from(Error::from(tree::Error::NoWrite))),
        }
    }

    /// Write: what `write` does is done in the unit's write, begun here if it is its first. A unit's first write takes
    /// the writer, and is refused if a commit since its snapshot changed what it read: by the journal's ranges while
    /// the journal holds every commit since, and by stamps once it does not. An error from `write` leaves the unit as
    /// it is, what `write` did before it kept: a caller that minds sets a mark first ([`Unit::savepoint`]).
    ///
    /// # Errors
    ///
    /// What `write` answered. At the unit's first write, and then the unit is ended: [`Error::Changed`];
    /// [`Error::Expired`] if its snapshot expired, or a recovery ran since it began;
    /// [`Error::WriteOpen`] if another unit of this database holds the writer; and what the kernel refused.
    pub fn write<T, E: From<Error>>(&mut self, write: impl FnOnce(&mut Tx<'_>) -> Result<T, E>) -> Result<T, E> {
        self.writing().map_err(E::from)?;
        let mut hold = self.db.inner.hold.borrow_mut();
        write(&mut Tx { tree: hold.tree() })
    }

    /// Set a mark, and say its number: what is done after it is undone by [`Unit::rollback`] to it. One set before the
    /// unit writes is a mark at its first write.
    ///
    /// # Errors
    ///
    /// What the tree refuses, and [`Error::Other`] if the unit has ended.
    pub fn savepoint(&mut self) -> Result<usize, Error> {
        match &mut self.is {
            Is::Reading { marks, .. } => {
                *marks += 1;
                Ok(*marks)
            }
            Is::Writing => Ok(self.db.inner.hold.borrow_mut().tree().savepoint()?),
            Is::Ended => Err(Error::from(tree::Error::NoWrite)),
        }
    }

    /// Undo what was done since `mark` was set, and take it and every later mark away.
    ///
    /// # Errors
    ///
    /// [`Error::Other`] if it was never set or has been taken away, and what the tree
    /// refuses.
    pub fn rollback(&mut self, mark: usize) -> Result<(), Error> {
        self.unmark(mark, true)
    }

    /// Take `mark` and every later one away, and keep what was done since.
    ///
    /// # Errors
    ///
    /// As [`Unit::rollback`].
    pub fn release(&mut self, mark: usize) -> Result<(), Error> {
        self.unmark(mark, false)
    }

    fn unmark(&mut self, mark: usize, back: bool) -> Result<(), Error> {
        match &mut self.is {
            Is::Reading { marks, .. } if (1..=*marks).contains(&mark) => {
                *marks = mark - 1;
                Ok(())
            }
            Is::Reading { .. } => Err(Error::from(tree::Error::NoSuchMark)),
            Is::Writing => {
                let mut hold = self.db.inner.hold.borrow_mut();
                let tree = hold.tree();
                if back {
                    tree.rollback(mark)?
                } else {
                    tree.release(mark)?
                }
                Ok(())
            }
            Is::Ended => Err(Error::from(tree::Error::NoWrite)),
        }
    }

    /// Commit what the unit wrote, and answer with its commit. A unit that never wrote commits nothing, and answers
    /// with the commit it read: what it read was of that one. One that wrote and rolled back all it did commits
    /// nothing either, and answers with the commit it took the writer at, which its reads after were of.
    ///
    /// # Errors
    ///
    /// As [`Db::write`] after its closure; [`Error::Other`] if the unit has ended.
    pub fn commit(mut self) -> Result<Commit, Error> {
        match core::mem::replace(&mut self.is, Is::Ended) {
            Is::Reading { reader, .. } => Ok(Commit { seq: reader.seq() }),
            Is::Writing => {
                let committed = self.db.inner.hold.borrow_mut().commit();
                let seq = committed?;
                self.db.committed_by_this_thread();
                Ok(Commit { seq })
            }
            Is::Ended => Err(Error::from(tree::Error::NoWrite)),
        }
    }

    /// Give the unit up: nothing it wrote is committed, and the writer is let go.
    ///
    /// # Errors
    ///
    /// What the kernel refused of giving it up, as [`Error::Poisoned`] if a sync of what a load inside it filled
    /// failed. It is given up all the same.
    pub fn abort(mut self) -> Result<(), Error> {
        match core::mem::replace(&mut self.is, Is::Ended) {
            Is::Writing => Ok(self.db.inner.hold.borrow_mut().give_up()?),
            _ => Ok(()),
        }
    }

    /// Become a write, if the unit is not one yet: take the writer, and check what was read against the commits since.
    fn writing(&mut self) -> Result<(), Error> {
        match &self.is {
            Is::Writing => return Ok(()),
            Is::Ended => return Err(Error::from(tree::Error::NoWrite)),
            Is::Reading { .. } => {}
        }
        let Is::Reading { reader, marks } = core::mem::replace(&mut self.is, Is::Ended) else {
            unreachable!("a unit reading was matched")
        };
        // The kernel checks what it read against the commits since, and gives the write up if it refuses: a recovery
        // to be run expires its snapshot as one since the unit began does, and the next call mends it.
        self.db.inner.hold.borrow_mut().begin_from(*reader, marks)?;
        self.is = Is::Writing;
        Ok(())
    }
}

impl Drop for Unit<'_> {
    /// A unit dropped while it writes is given up; one dropped as its thread unwinds is let go of as a write that
    /// panicked is, for the next writer to mend.
    fn drop(&mut self) {
        if matches!(self.is, Is::Writing) {
            // Nothing else holds the kernel: one unit writes at a time, every borrow of it ends before the caller's
            // code runs but inside this unit's own calls, which borrow the unit, and as a thread unwinds out of one of
            // them its borrow is dropped before the unit is. A change that breaks this would leave the writer held.
            let Ok(mut hold) = self.db.inner.hold.try_borrow_mut() else {
                if cfg!(debug_assertions) {
                    unreachable!("a unit that writes is dropped while the kernel is borrowed");
                }
                return;
            };
            if std::thread::panicking() {
                hold.abandon();
            } else {
                let _ = hold.give_up();
            }
        }
    }
}

/// Scratch, never merged: grows, pages grown, cuts and pages cut so far.
pub fn scratch_counts() -> [u64; 4] {
    core::array::from_fn(|n| hardwood_kernel::store::SCRATCH_COUNTS[n].load(Ordering::Relaxed))
}

/// Scratch, never merged: scratch/aside-no-churn, switched on.
pub fn scratch_no_churn() {
    hardwood_kernel::store::SCRATCH_NO_CHURN.store(true, Ordering::Relaxed);
}

/// Scratch, never merged: have the data file grow by one part in `part` of itself at the least.
pub fn scratch_grows_by_a(part: u64) {
    hardwood_kernel::store::SCRATCH_GROWS_BY_A.store(part, Ordering::Relaxed);
}

/// Scratch, never merged: whether a checkpoint is taken by the writer, as on master, and how many the writer and
/// the thread aside have taken.
pub static SCRATCH_INLINE: AtomicBool = AtomicBool::new(false);
/// Scratch, never merged.
pub static SCRATCH_BY_WRITER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Scratch, never merged.
pub static SCRATCH_BY_THREAD: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A database, as this thread has it open.
#[derive(Clone)]
pub struct Db {
    inner: Rc<Inner>,
}

impl fmt::Debug for Db {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Db").field("dir", &self.inner.dir).finish_non_exhaustive()
    }
}

struct Inner {
    dir: PathBuf,
    /// How many bytes its pages are: what the file was made with.
    page_size: u32,
    /// What it was opened with, and is attached again with: a later open's feed cap among them.
    options: Cell<Options>,
    hold: RefCell<Hold<Directory>>,
    /// Whether this thread has committed to it since it opened it.
    wrote: Cell<bool>,
    /// What the last checkpoint a write took was refused with, if it was.
    checkpoint_failed: RefCell<Option<Error>>,
    /// Leases of values let go while the database was in use, inside a write: ended as the next value is staged. A
    /// database let go gives up what it leased with its own lock, and the next to lease ends it.
    let_go: RefCell<Vec<Lease>>,
    /// The commit its open came back to, if the recovery found a write cut short.
    restored: Option<Seq>,
    /// Scratch, never merged: a thread of this one's that takes the checkpoints its writes ask for, with a database
    /// of its own, made at the first ask; and whether one is asked for and not yet taken.
    aside: RefCell<Option<Sender<()>>>,
    asked: Arc<AtomicBool>,
    /// Whether this is the checkpointer's own, which asks no thread.
    is_aside: bool,
}

impl Inner {
    /// End a lease of a value let go: now if the database is free, and if not, as the next value is staged. One a
    /// commit ended by linking it is ended already, and nothing is done.
    fn let_go(&self, lease: Lease) {
        match self.hold.try_borrow_mut() {
            Ok(mut hold) => {
                let _ = hold.end_lease(lease);
            }
            Err(_) => self.let_go.borrow_mut().push(lease),
        }
    }

    /// End the leases let go while the database was in use.
    fn end_let_go(&self, hold: &mut Hold<Directory>) {
        for lease in self.let_go.take() {
            let _ = hold.end_lease(lease);
        }
    }
}

impl Drop for Inner {
    /// A clean close (`Hold::close`): a checkpoint taken by a thread that wrote, so that the next open finds nothing
    /// to replay (`docs/design.md`, Recovery), and the journal synced, so that it finds nothing a loss of power cut
    /// short ([`Db::restored`]); never waiting for a writer, which closes cleanly in its turn. A thread that is
    /// unwinding does none of it, and leaves what a close that was not clean leaves.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.hold.get_mut().close(self.wrote.get());
        }
    }
}

thread_local! {
    /// Each database this thread has open, by its directory's path with every link and `..` taken out.
    static OPEN: RefCell<HashMap<PathBuf, Weak<Inner>>> = RefCell::new(HashMap::new());
}

/// Sixteen bytes no other database has: the clock, the process and an address, mixed.
fn drawn() -> Database {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    let here = &raw const now as usize as u128;
    let mut x = now ^ (u128::from(std::process::id()) << 64) ^ here.rotate_left(41);
    for _ in 0..2 {
        x ^= x >> 67;
        x = x.wrapping_mul(0x2360_ed05_1fc6_5da4_4385_df64_9fcc_f645);
    }
    x.to_le_bytes()
}

/// How a database is opened ([`Db::open_with`]): as [`Db::open`] opens one, but for what is said.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Options {
    feed_cap_segments: Option<u64>,
    test_no_sync: bool,
    page_size: Option<u32>,
}

impl Options {
    /// The journal kept for a feed's cursors no more than `segments` of its segments behind its tail, 16 MiB each,
    /// where it is otherwise kept for 4, 64 MiB: a cursor further behind is answered that the journal no longer holds
    /// what followed it, and its consumer reads the tree again. For a test whose cursors fall behind, without writing
    /// so much. It is this process's, as what is trimmed is trimmed by the process that takes the checkpoint.
    #[must_use]
    pub fn feed_cap_segments(self, segments: u64) -> Options {
        Options { feed_cap_segments: Some(segments), ..self }
    }

    /// design.md's one unsafe mode, for tests: the database is made by a system that does not sync, whose sync of a
    /// file or of the directory returns without writing. What is committed lasts the process's death, as the system
    /// keeps it, and nothing is promised of it after the machine's crash or a loss of power: what the system kept.
    /// The data file says so in its first bytes, and the database is opened only with it, as one made without it
    /// is opened only without ([`Error::TestNoSync`]).
    #[must_use]
    pub fn test_no_sync(self) -> Options {
        Options { test_no_sync: true, ..self }
    }

    /// Pages of `bytes` for a database this open makes, where they are otherwise 4 KiB: a power of two from 4 to 64
    /// KiB ([`Error::PageSize`] for another, before anything is made). A database that is there already is opened at
    /// the size it was made with, whatever this says, as a page's size is the file's ([`Db::page_size`] says which).
    #[must_use]
    pub fn page_size(self, bytes: u32) -> Options {
        Options { page_size: Some(bytes), ..self }
    }
}

/// This process's system for the database in `dir`, as `options` say.
fn system(dir: &Path, options: Options) -> std::io::Result<Directory> {
    let system = Directory::open(dir)?;
    Ok(if options.test_no_sync { system.without_sync() } else { system })
}

/// This process attached to the database in `dir`: made if there is none, joined or recovered if there is.
fn attach(dir: &Path, options: Options) -> Result<Hold<Directory>, Error> {
    let mut hold = attached(dir, options)?;
    if let Some(segments) = options.feed_cap_segments {
        hold.set_feed_cap(segments);
    }
    Ok(hold)
}

/// A database opened to read, which writes nothing: what a directory mounted read-only can be opened as
/// (`docs/design.md`, Read-only media). It makes no file, takes no lock, holds no slot and syncs nothing, and it
/// has nothing that writes, so no write reaches the database through it.
///
/// It reads the commit the journal held whole when it opened, the newest of them, whether the last writer closed
/// or was killed: every commit answered durable among them. A writer through another mount does not know it is
/// there, so a read of it lasts while the checkpoint it stands on is the newest or the one before, and is
/// [`Error::Expired`] after; it is then opened again to read what was written since. On media nobody writes, a read
/// never expires.
pub struct ReadOnly {
    unlocked: RefCell<Unlocked<Directory>>,
}

impl fmt::Debug for ReadOnly {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadOnly").field("seq", &self.unlocked.borrow().seq()).finish_non_exhaustive()
    }
}

impl ReadOnly {
    /// Open the database in the directory `path` to read, writing nothing.
    ///
    /// # Errors
    ///
    /// What the system refuses, a directory with no database in it among it; and what replaying its journal
    /// refuses.
    pub fn open(path: impl AsRef<Path>) -> Result<ReadOnly, Error> {
        let dir = path.as_ref();
        let mut bytes = [0; Header::BYTES];
        std::io::Read::read_exact(&mut std::fs::File::open(dir.join("data"))?, &mut bytes)?;
        let header = Header::from_bytes(&bytes).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        let unlocked = Unlocked::open(Directory::open_reading(dir)?, header.database(), SEGMENT)?;
        Ok(ReadOnly { unlocked: RefCell::new(unlocked) })
    }

    /// The commit it reads.
    #[must_use]
    pub fn seq(&self) -> Seq {
        self.unlocked.borrow().seq()
    }

    /// Read, and answer with what `read` answered and the number of the commit it read.
    ///
    /// Each `read` ends by checking the journal's checkpoints, once for the whole `read` and not once a get: it reads
    /// again what of the journal no record says was synced, up to where its last reading ended, and on from there what
    /// a writer appended since. With no writer, and the last commit synced, that is one record and eight bytes.
    ///
    /// # Errors
    ///
    /// What `read` answered, and [`Error::Expired`] if the checkpoint it stands on is no longer the newest or the
    /// one before, whatever `read` answered.
    pub fn read<T, E: From<Error>>(&self, read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>) -> Result<(T, Seq), E> {
        let mut unlocked = self.unlocked.borrow_mut();
        let mut failed = None;
        let answer = unlocked.read(|tree| {
            let from = tree.store().pages_read();
            read(&mut Snap { tree, from, at: At::Writing }).map_err(|error| {
                failed = Some(error);
                tree::Error::NoWrite
            })
        });
        match answer {
            Ok(answer) => Ok((answer, unlocked.seq())),
            Err(commit::Error::Expired) => Err(E::from(Error::Expired)),
            Err(refused) => Err(failed.unwrap_or_else(|| E::from(refused.into()))),
        }
    }
}

/// What [`attach`] attaches, with the kernel's feed cap.
fn attached(dir: &Path, options: Options) -> Result<Hold<Directory>, Error> {
    // The header's bytes alone, and not the whole file, which may be large.
    let header = |dir: &Path| -> Option<Header> {
        let mut bytes = [0; Header::BYTES];
        std::io::Read::read_exact(&mut std::fs::File::open(dir.join("data")).ok()?, &mut bytes).ok()?;
        Header::from_bytes(&bytes).ok()
    };
    if let Some(header) = header(dir) {
        return Ok(Hold::open(system(dir, options)?, header.database(), SEGMENT)?);
    }
    match Hold::make(system(dir, options)?, options.page_size.unwrap_or(Header::PAGE), drawn(), SEGMENT, 1) {
        Ok(hold) => Ok(hold),
        // Another process made it first: open what it made.
        Err(commit::Error::Tree(tree::Error::Store(_))) if header(dir).is_some() => {
            let header = header(dir).expect("it is there");
            Ok(Hold::open(system(dir, options)?, header.database(), SEGMENT)?)
        }
        Err(error) => Err(error.into()),
    }
}

/// How many times a call is made again after its session was recovered or its process attached again.
const AGAIN: usize = 3;

impl Db {
    /// Open the database in the directory `path`, made if it is not there. A database this thread has open
    /// already is the same one.
    ///
    /// # Errors
    ///
    /// What the system refuses, and what recovering the database refuses.
    pub fn open(path: impl AsRef<Path>) -> Result<Db, Error> {
        Db::open_with(path, Options::default())
    }

    /// Open the database in the directory `path` as `options` say, made if it is not there. A database this thread
    /// has open already is the same one, and a feed cap given takes the place of the one it had.
    ///
    /// # Errors
    ///
    /// [`Error::TestNoSync`] if the database was made with [`Options::test_no_sync`] and `options` do not have it, or
    /// the other way; [`Error::PageSize`] for a page size no database is made with, before anything is made; what the
    /// system refuses; and what recovering the database refuses.
    pub fn open_with(path: impl AsRef<Path>, options: Options) -> Result<Db, Error> {
        Db::opened(path.as_ref(), options, false)
    }

    /// Scratch, never merged: the checkpointer's own, which is no part of this thread's table.
    fn open_aside(dir: &Path, options: Options) -> Result<Db, Error> {
        Db::opened(dir, options, true)
    }

    fn opened(dir: &Path, options: Options, is_aside: bool) -> Result<Db, Error> {
        if let Some(bytes) = options.page_size.filter(|bytes| Header::new(*bytes, [0; 16]).is_err()) {
            return Err(Error::PageSize { bytes });
        }
        std::fs::create_dir_all(dir)?;
        let key = std::fs::canonicalize(dir)?;
        if let Some(inner) = OPEN.with(|open| open.borrow().get(&key).and_then(Weak::upgrade)).filter(|_| !is_aside) {
            let had = inner.options.get();
            if had.test_no_sync != options.test_no_sync {
                return Err(Error::TestNoSync { file_syncs: !had.test_no_sync });
            }
            if let Some(segments) = options.feed_cap_segments {
                inner.hold.borrow_mut().set_feed_cap(segments);
                inner.options.set(Options { feed_cap_segments: Some(segments), ..had });
            }
            return Ok(Db { inner });
        }
        let mut hold = attach(dir, options)?;
        let page_size = hold.tree().store().page_size() as u32;
        let inner = Rc::new(Inner {
            dir: dir.to_path_buf(),
            page_size,
            options: Cell::new(options),
            restored: hold.restored(),
            hold: RefCell::new(hold),
            wrote: Cell::new(false),
            checkpoint_failed: RefCell::new(None),
            let_go: RefCell::new(Vec::new()),
            aside: RefCell::new(None),
            asked: Arc::new(AtomicBool::new(false)),
            is_aside,
        });
        if !is_aside {
            OPEN.with(|open| open.borrow_mut().insert(key, Rc::downgrade(&inner)));
        }
        Ok(Db { inner })
    }

    /// What the kernel refused before anything of the caller's ran, dealt with: a poisoned session recovered, an
    /// expired process attached again. Anything else is the caller's.
    fn mend(&self, refused: &commit::Error) -> Result<(), Error> {
        let mut hold = self.inner.hold.borrow_mut();
        match refused {
            commit::Error::Poisoned => match hold.recover() {
                Ok(_) => Ok(()),
                Err(commit::Error::Expired) => {
                    *hold = attach(&self.inner.dir, self.inner.options.get())?;
                    Ok(())
                }
                Err(error) => Err(error.into()),
            },
            commit::Error::Expired => {
                *hold = attach(&self.inner.dir, self.inner.options.get())?;
                Ok(())
            }
            other => Err((*other).into()),
        }
    }

    /// One commit of what `write` does, answered with what it answered. An error from `write` gives the write
    /// up, and is answered as it is. A write that did nothing, or rolled back all it did, commits nothing: it is
    /// answered with the newest commit, which it read, and takes no number, appends no record and wakes nobody.
    ///
    /// A session that needs it is recovered first, and the recovery may lose commits that were not durable. What the
    /// caller read outside `write` may have been of one, and a caller that minds asks of it inside ([`Tx::holds`]).
    ///
    /// # Errors
    ///
    /// What `write` answered; and what the kernel refused, after recovering a poisoned session and attaching
    /// again an expired process.
    pub fn write<T, E: From<Error>>(&self, write: impl FnOnce(&mut Tx<'_>) -> Result<T, E>) -> Result<(T, Commit), E> {
        let mut unit = self.writer().map_err(E::from)?;
        match unit.write(write) {
            Ok(answer) => Ok((answer, unit.commit().map_err(E::from)?)),
            // The write is given up, and what the caller said is answered; what giving it up was refused with, a
            // session poisoned, is met by the next call.
            Err(failed) => {
                let _ = unit.abort();
                Err(failed)
            }
        }
    }

    /// Begin a unit the caller holds: one tracked snapshot of the newest commit, read without the writer, which
    /// becomes a write at its first write ([`Unit::write`]) and is committed ([`Unit::commit`]) or given up
    /// ([`Unit::abort`]) by the caller, one call at a time. One dropped with neither is given up. [`Db::write`] is a
    /// unit that writes from its start.
    ///
    /// A unit that writes holds the writer until it ends, as an LMDB write transaction does, and nothing bounds how
    /// long. Its snapshot's slot has a lease, which a unit held long before it writes may outlive: it is then refused
    /// as expired, and begun again.
    ///
    /// What else takes the writer waits for it, in every thread and process, and on the unit's own thread is refused
    /// with [`Error::WriteOpen`]: a value staged or let go ([`Db::stage`]), so a value is staged before the unit's
    /// first write or after it ends. A sync ([`Db::wait_durable`]) does not take it from a unit: on the unit's own
    /// thread it makes the commit before the unit's write durable, under the lock the unit holds, and elsewhere it
    /// syncs without the lock where its process vouches for every record it syncs, as LMDB's writer holds off writers
    /// alone. A process that cannot vouch waits for the unit, since appending again is the writer's: one that joined
    /// as a commit may have been appended, until it has had the writer once. Whether a number of an earlier epoch is
    /// durable is answered under the writer, and so waits for the unit too.
    ///
    /// # Errors
    ///
    /// What the kernel refused, after recovering a poisoned session and attaching again an expired process.
    pub fn begin(&self) -> Result<Unit<'_>, Error> {
        let mut reader = self.reader(false)?;
        reader.read(|tree| {
            tree.track();
            Ok(())
        })?;
        Ok(Unit { db: self, is: Is::Reading { reader: Box::new(reader), marks: 0 } })
    }

    /// A unit that writes from its start: the writer taken now, after recovering a poisoned session and attaching
    /// again an expired process.
    fn writer(&self) -> Result<Unit<'_>, Error> {
        for _ in 0..AGAIN {
            let begun = self.inner.hold.borrow_mut().begin();
            match begun {
                Ok(_) => return Ok(Unit { db: self, is: Is::Writing }),
                Err(refused) => self.mend(&refused)?,
            }
        }
        Err(Error::Poisoned)
    }

    /// After a commit of this thread's: it wrote, and a checkpoint is forced once the journal or the pages waiting pass
    /// a bound, in the write that passed it (Backpressure, `docs/design.md`). The commit is made whatever it answers,
    /// so what it was refused with is kept to be asked for.
    fn committed_by_this_thread(&self) {
        self.inner.wrote.set(true);
        let mut hold = self.inner.hold.borrow_mut();
        if !hold.wants_checkpoint() {
            return;
        }
        // Scratch, never merged: past twice the bound the writer takes it itself, as before; at the bound a thread
        // of its own is asked, and the write goes on.
        if self.inner.is_aside || SCRATCH_INLINE.load(Ordering::Relaxed) || hold.wants_checkpoint_past(2) {
            *self.inner.checkpoint_failed.borrow_mut() = hold.checkpoint().err().map(Error::from);
            SCRATCH_BY_WRITER.fetch_add(1, Ordering::Relaxed);
            return;
        }
        drop(hold);
        if self.inner.asked.swap(true, Ordering::AcqRel) {
            return;
        }
        let mut aside = self.inner.aside.borrow_mut();
        if aside.is_none() {
            let (tell, told) = channel::<()>();
            let (dir, options, asked) = (self.inner.dir.clone(), self.inner.options.get(), self.inner.asked.clone());
            std::thread::spawn(move || {
                let Ok(db) = Db::open_aside(&dir, options) else { return };
                while told.recv().is_ok() {
                    let _ = db.inner.hold.borrow_mut().checkpoint();
                    SCRATCH_BY_THREAD.fetch_add(1, Ordering::Relaxed);
                    asked.store(false, Ordering::Release);
                }
            });
            *aside = Some(tell);
        }
        if aside.as_ref().is_some_and(|tell| tell.send(()).is_err()) {
            self.inner.asked.store(false, Ordering::Release);
        }
    }

    /// A reader of the newest commit, by a slot of this process's: kept however long it reads if `kept`. A poisoned
    /// session is recovered and an expired process attached again first.
    fn reader(&self, kept: bool) -> Result<Reader<Directory>, Error> {
        for _ in 0..AGAIN {
            let mut hold = self.inner.hold.borrow_mut();
            let started = if kept { hold.read_kept() } else { hold.read() };
            drop(hold);
            match started {
                Ok(started) => return Ok(started),
                Err(refused) => self.mend(&refused)?,
            }
        }
        Err(Error::Poisoned)
    }

    /// The commit this database came back to, if the recovery its open ran found a write cut short: a crash cut it,
    /// every process dying or the power going, and what it was writing is not there. Nothing for an open that joined
    /// processes that have it open, or after a clean close, whatever came before it. A database this thread had open
    /// already is the same one, and says what it said. It goes by what the journal shows past where reading stopped,
    /// so a crash that left no trace there is not said, and a number a caller holds is answered by [`Db::durable`], as
    /// ever.
    #[must_use]
    pub fn restored(&self) -> Option<Commit> {
        self.inner.restored.map(|seq| Commit { seq })
    }

    /// How many bytes the database's pages are: what it was made with ([`Options::page_size`]), whatever the open that
    /// opened it asked.
    #[must_use]
    pub fn page_size(&self) -> u32 {
        self.inner.page_size
    }

    /// What the last checkpoint one of this thread's writes took was refused with, if it was: the commit was made
    /// all the same, and the journal is kept until one is taken. Nothing once one is taken.
    #[must_use]
    pub fn checkpoint_failed(&self) -> Option<Error> {
        self.inner.checkpoint_failed.borrow().clone()
    }

    /// Read one snapshot, and answer with what `read` answered and the number of the commit it read: what is let
    /// out of it is let out once that number is durable.
    ///
    /// # Errors
    ///
    /// What `read` answered; [`Error::Expired`] if the snapshot expired under it; and
    /// what the kernel refused, after recovering and attaching again.
    pub fn read<T, E: From<Error>>(&self, read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>) -> Result<(T, Seq), E> {
        self.read_as(false, false, read).map(|(answer, seq, _)| (answer, seq))
    }

    /// Read one snapshot as [`Db::read`] does, but keep it however long the read takes: no writer, in this process or
    /// another, expires it, and what it reads is not used again until it ends. A backup is read so
    /// (`docs/design.md`, Retained roots): it holds back the file's space while it runs, as nothing else does, and
    /// goes with its process. A recovery run while it reads expires it as it does every read.
    ///
    /// # Errors
    ///
    /// As [`Db::read`]; expired only by a recovery.
    pub fn read_kept<T, E: From<Error>>(
        &self,
        read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>,
    ) -> Result<(T, Seq), E> {
        self.read_as(false, true, read).map(|(answer, seq, _)| (answer, seq))
    }

    /// Read one snapshot as [`Db::read`] does, and answer also with every range the read touched
    /// (`docs/design.md`, Tracked reads): a watch is those ranges and the commit read. It is stale once a commit
    /// after that one says it changed a range that meets one of them ([`Db::changes`]), or, for a watch that fell
    /// behind the journal, once the stamps say so ([`Snap::changed_since`]).
    ///
    /// # Errors
    ///
    /// As [`Db::read`].
    pub fn read_tracked<T, E: From<Error>>(
        &self,
        read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>,
    ) -> Result<(T, Seq, Ranges), E> {
        self.read_as(true, false, read).map(|(answer, seq, ranges)| (answer, seq, ranges.unwrap_or_default()))
    }

    fn read_as<T, E: From<Error>>(
        &self,
        tracked: bool,
        kept: bool,
        read: impl FnOnce(&mut Snap<'_>) -> Result<T, E>,
    ) -> Result<(T, Seq, Option<Ranges>), E> {
        let mut reader = self.reader(kept).map_err(E::from)?;
        let mut failed = None;
        let mut touched = None;
        let answer = reader.read(|tree| {
            if tracked {
                tree.track();
            }
            let from = tree.store().pages_read();
            let answer = read(&mut Snap { tree, from, at: At::Newest }).map_err(|error| {
                failed = Some(error);
                tree::Error::NoWrite
            });
            touched = tree.tracked();
            answer
        });
        match answer {
            Ok(answer) => Ok((answer, reader.seq(), touched)),
            // Expired, the snapshot's pages may have been used again under it, and what the caller made of them,
            // its own error included, is not answered.
            Err(commit::Error::Expired) => Err(E::from(Error::Expired)),
            Err(refused) => Err(failed.unwrap_or_else(|| E::from(refused.into()))),
        }
    }

    /// Each commit published after `after`, in order, with the ranges it says it changed, every process's alike:
    /// what a watch is held to. Nothing if the journal no longer holds every commit after `after`: a watch that fell
    /// that far behind asks the stamps instead, and a feed consumer rebuilds.
    ///
    /// # Errors
    ///
    /// What the kernel refused, after recovering and attaching again.
    pub fn changes(&self, after: Seq) -> Result<Option<Vec<(Seq, Ranges)>>, Error> {
        for _ in 0..AGAIN {
            let read = self.inner.hold.borrow_mut().changes(after);
            match read {
                Ok(changes) => return Ok(changes),
                Err(refused) => self.mend(&refused)?,
            }
        }
        Err(Error::Poisoned)
    }

    /// Whether the commit of `seq` is durable, lost, or not yet either. [`Seq::NONE`], before every commit, is
    /// durable.
    ///
    /// It is a read, and syncs nothing: a process a recovery expired attaches again, which writes nothing, but a
    /// session that failed is not recovered here, as a recovery syncs. Until a call that mends recovers it, such as
    /// [`Db::wait_durable`], a commit not answered durable before is not yet either.
    ///
    /// A commit answered durable is durable: no recovery loses it. But after a recovery, a database opened again among
    /// them, a commit of the history before it is answered not yet, though it was answered durable before, until the
    /// session's epoch is begun, by a sync or its first write, and that is durable. [`Db::wait_durable`] does both, and
    /// answers it durable. A caller that lets output out once its commit is durable does not take back what it let out
    /// when a later answer is not yet.
    ///
    /// # Errors
    ///
    /// What the kernel refused, after attaching again.
    pub fn durable(&self, seq: Seq) -> Result<Durability, Error> {
        for _ in 0..AGAIN {
            let asked = self.inner.hold.borrow_mut().durable(seq);
            match asked {
                Ok(answer) => return Ok(answer),
                Err(commit::Error::Poisoned) => return Ok(Durability::NotYet),
                Err(refused) => self.mend(&refused)?,
            }
        }
        Err(Error::Poisoned)
    }

    /// Sync until the commit of `seq` is durable or lost, and say which.
    ///
    /// # Errors
    ///
    /// What the kernel refused: a sync that fails poisons the session, and the commit is answered by the
    /// recovery that follows.
    pub fn wait_durable(&self, seq: Seq) -> Result<Durability, Error> {
        for _ in 0..AGAIN {
            match self.durable(seq) {
                Ok(Durability::NotYet) => {}
                Ok(answer) => return Ok(answer),
                Err(other) => return Err(other),
            }
            let synced = self.inner.hold.borrow_mut().sync_to(seq);
            if let Err(refused) = synced {
                self.mend(&refused)?;
            }
        }
        self.durable(seq)
    }

    /// How many times this process gave up on the sync lock since it last attached, the lock's holder making no
    /// progress, and synced without it (design.md, Group sync). A recovery attaches again, and the count begins again.
    /// For readings, which count it over a run; not part of the door.
    #[doc(hidden)]
    #[must_use]
    pub fn sync_lock_passed(&self) -> u64 {
        self.inner.hold.borrow().passed()
    }

    /// The newest commit published.
    #[must_use]
    pub fn committed(&self) -> Seq {
        self.inner.hold.borrow().lock_file().committed()
    }

    /// Sleep until a commit after `after` is published, by any process, and say the newest then; or until `within`
    /// has gone by, and say nothing, so that a thread blocked here looks up at least that often (to stop when its
    /// database is closed, say). A commit there is is said however little time was given, none at all included.
    ///
    /// # Errors
    ///
    /// What the kernel refused, after recovering and attaching again.
    pub fn wait_for_commit(&self, after: Seq, within: Duration) -> Result<Option<Seq>, Error> {
        let until = Instant::now().checked_add(within);
        let mut mended = 0;
        loop {
            // What is left is measured here only for a wait made again after a mend.
            let waited = self.inner.hold.borrow_mut().wait_for(after, milliseconds_left(until, Instant::now()));
            match waited {
                Ok(seq) => return Ok(seq),
                Err(refused) => {
                    self.mend(&refused)?;
                    mended += 1;
                    if mended == AGAIN {
                        return Err(Error::Poisoned);
                    }
                }
            }
        }
    }

    /// The database outside a write, for staging.
    ///
    /// # Panics
    ///
    /// Inside a write: a value is staged outside the writer lock, and sealed before the write that links it.
    fn staging(&self) -> RefMut<'_, Hold<Directory>> {
        self.inner.hold.try_borrow_mut().expect("a value is staged outside a write")
    }

    /// Stage a value of `len` bytes, to be given a piece at a time ([`Staged::fill`]), sealed and linked by a write
    /// ([`Tx::link`]): how a value written as it arrives, or too large to hold in memory, is put. One longer than a
    /// cell is written straight to pages leased to this process, outside the writer lock, and its commit writes
    /// none of it again; a shorter one is held here and put. What is let go unlinked gives its pages back.
    ///
    /// # Errors
    ///
    /// [`Error::NoLease`] if every lease is taken, and what the kernel refused, after
    /// recovering and attaching again.
    ///
    /// # Panics
    ///
    /// Inside a write.
    pub fn stage(&self, len: u64) -> Result<Staged, Error> {
        let size = self.staging().tree().store().page_size();
        let mut staged = Staged { db: self.clone(), len, written: 0, size, lease: None, held: Vec::new() };
        if len <= in_a_cell(size) {
            return Ok(staged);
        }
        for _ in 0..AGAIN {
            let mut hold = self.staging();
            self.inner.end_let_go(&mut hold);
            let leased = hold.lease(len.div_ceil(size as u64));
            drop(hold);
            match leased {
                Ok(lease) => {
                    staged.lease = Some(lease);
                    return Ok(staged);
                }
                Err(refused) => self.mend(&refused)?,
            }
        }
        Err(Error::Poisoned)
    }
}

impl Db {
    /// Begin to build a tree aside, from rows given in order ([`Loading::put`]), to be planted by a write
    /// ([`Tx::plant`]): how a bulk load or a restore is written. Its leaves are written as they fill, at full fill,
    /// and its branches once the last row is given, into pages leased to this process outside the writer lock; the
    /// commit that plants it writes none of them again, and no row of it is in the journal. What is let go unplanted
    /// gives its pages back.
    ///
    /// # Panics
    ///
    /// Inside a write.
    #[must_use]
    pub fn load(&self) -> Loading {
        let mut hold = self.staging();
        self.inner.end_let_go(&mut hold);
        let loading = hold.begin_load(tree::Layout::default()).expect("the default layout is sound");
        drop(hold);
        Loading { db: self.clone(), loading: Some(loading) }
    }
}

/// A tree being built aside ([`Db::load`]): given its rows in order, and then sealed.
pub struct Loading {
    db: Db,
    loading: Option<commit::Loading>,
}

impl fmt::Debug for Loading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loading").finish_non_exhaustive()
    }
}

impl Loading {
    /// Give it a row past every row given before. A leaf it fills is written.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] for a key that is not past the last one given; what the kernel
    /// refuses as it leases more pages, [`Error::NoLease`] among it, and what the system refuses. Nothing of
    /// the row is then taken, and it may be given again.
    ///
    /// # Panics
    ///
    /// Inside a write.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        let loading = self.loading.as_mut().expect("it is loading until it is sealed");
        self.db.staging().load(loading, key, value).map_err(Error::from)
    }

    /// Write its branches, sync it all and read it back: the tree, ready to be planted. Refused, it is let go with its
    /// pages, and loaded again.
    ///
    /// # Errors
    ///
    /// What [`Loading::put`] refuses as the last leaf and the branches are written; [`Error::Poisoned`] if the sync
    /// fails, as any of the data file does; and what reading it back refuses.
    ///
    /// # Panics
    ///
    /// Inside a write.
    pub fn seal(mut self) -> Result<Loaded, Error> {
        let loading = self.loading.as_mut().expect("it is loading until it is sealed");
        // Refused, it is let go with its leases, as a load dropped is.
        let planted = self.db.staging().loaded(loading).map_err(Error::from)?;
        let leases = self.loading.take().expect("it was loading").into_leases();
        Ok(Loaded { db: Some(self.db.clone()), leases, planted })
    }
}

impl Drop for Loading {
    /// Its pages are given back.
    fn drop(&mut self) {
        if let Some(loading) = self.loading.take() {
            loading.into_leases().into_iter().for_each(|lease| self.db.inner.let_go(lease));
        }
    }
}

/// A tree being built aside inside a write ([`Tx::load`]): given its rows in order, and then sealed.
pub struct TxLoading<'t> {
    tree: &'t mut Tree<Handle>,
    load: tree::Load,
}

impl fmt::Debug for TxLoading<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TxLoading").finish_non_exhaustive()
    }
}

impl TxLoading<'_> {
    /// Give it a row past every row given before. A leaf it fills is written.
    ///
    /// # Errors
    ///
    /// [`Error::OutOfOrder`] for a key that is not past the last one given, and what the
    /// system refuses as a leaf is written or the file grows. Nothing of the row is then taken, and it may be given
    /// again.
    pub fn put(&mut self, key: &[u8], value: &[u8]) -> Result<(), Error> {
        Ok(self.tree.load_row(&mut self.load, key, value)?)
    }

    /// Write its branches, sync it all and read it back: the tree, ready to be planted by the write it is in.
    ///
    /// # Errors
    ///
    /// What [`TxLoading::put`] refuses as the last leaf and the branches are written, what the sync refuses, and what
    /// reading it back refuses. A sync that fails ends the session, as any failed sync of the data file does: the write
    /// is refused [`Error::Poisoned`] whatever its closure answers, and the next is recovered first.
    pub fn seal(mut self) -> Result<Loaded, Error> {
        let planted = self.tree.loaded(&mut self.load)?;
        Ok(Loaded { db: None, leases: Vec::new(), planted })
    }
}

/// A tree built aside, synced and read back, to be planted by a write ([`Tx::plant`]). Let go unplanted, its pages
/// are given back; planted, the commit that plants them ends their leases. One built inside a write ([`Tx::load`])
/// has none: its pages are the write's, and those no plant it commits names are free once it ends.
pub struct Loaded {
    /// The database it leased from: none for one built inside a write, which leased nothing.
    db: Option<Db>,
    leases: Vec<Lease>,
    /// None if it was given no row.
    planted: Option<tree::Planted>,
}

impl Loaded {
    /// How many rows it holds.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.planted.as_ref().map_or(0, tree::Planted::count)
    }
}

impl fmt::Debug for Loaded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Loaded").field("count", &self.count()).finish_non_exhaustive()
    }
}

impl Drop for Loaded {
    /// Its pages are given back, if no commit planted them.
    fn drop(&mut self) {
        if let Some(db) = &self.db {
            self.leases.drain(..).for_each(|lease| db.inner.let_go(lease));
        }
    }
}

/// The most bytes of a value a cell holds, for pages of `size` bytes: a longer one lies in pages of its own.
fn in_a_cell(size: usize) -> u64 {
    Limits::of(size).value.max(tree::LIFTED) as u64
}

/// A value being staged ([`Db::stage`]): given its bytes in order, a piece at a time, and then sealed.
pub struct Staged {
    db: Db,
    len: u64,
    written: u64,
    size: usize,
    /// The pages it is written into, if it is longer than a cell.
    lease: Option<Lease>,
    /// What is given and not yet written: the bytes after the last whole page, or all of a value a cell holds.
    held: Vec<u8>,
}

impl fmt::Debug for Staged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Staged").field("len", &self.len).field("written", &self.written).finish_non_exhaustive()
    }
}

impl Staged {
    /// Give it the bytes after those given before. Each whole page is written as it is made, and what is short of one
    /// is held until it is made or the value is sealed. A fill that fails may be given again.
    ///
    /// # Errors
    ///
    /// [`Error::Length`] if it would be longer than it was staged as; what the system refuses. Either way nothing of
    /// it is taken.
    ///
    /// # Panics
    ///
    /// Inside a write.
    pub fn fill(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let written = self.written + bytes.len() as u64;
        if written > self.len {
            return Err(Error::Length { staged: self.len, written });
        }
        let Some(lease) = &self.lease else {
            self.held.extend_from_slice(bytes);
            self.written = written;
            return Ok(());
        };
        let size = self.size;
        // Whole pages are written where they go, so one given again is written again over itself. What is held is
        // less than a page.
        let mut page = self.written / size as u64;
        let mut hold = self.db.staging();
        // The page that was begun is made whole first, if these bytes make it so; they are all taken if they do not.
        let take = (size - self.held.len()).min(bytes.len());
        let (mut held, rest) = ([&self.held[..], &bytes[..take]].concat(), &bytes[take..]);
        if held.len() == size {
            hold.fill(lease, page, &held)?;
            page += 1;
            held.clear();
        }
        let whole = rest.len() / size * size;
        if whole > 0 {
            hold.fill(lease, page, &rest[..whole])?;
        }
        held.extend_from_slice(&rest[whole..]);
        self.held = held;
        self.written = written;
        Ok(())
    }

    /// Write what is held, sync it all and read it back to be hashed: the value, ready to be linked. Refused, nothing
    /// is staged, and the value is staged again.
    ///
    /// # Errors
    ///
    /// [`Error::Length`] if it was given fewer bytes than it was staged as. [`Error::Poisoned`] if the sync
    /// fails, as any of the data file does: the next call recovers the session.
    ///
    /// # Panics
    ///
    /// Inside a write.
    pub fn seal(mut self) -> Result<Sealed, Error> {
        if self.written != self.len {
            return Err(Error::Length { staged: self.len, written: self.written });
        }
        let Some(lease) = &self.lease else {
            return Ok(Sealed { db: self.db.clone(), lease: None, value: Kept::Here(std::mem::take(&mut self.held)) });
        };
        let page = self.written / self.size as u64;
        // Refused, it is let go with its lease.
        let spill = {
            let mut hold = self.db.staging();
            if !self.held.is_empty() {
                hold.fill(lease, page, &self.held)?;
            }
            hold.sealed(lease, self.len)?
        };
        Ok(Sealed { db: self.db.clone(), lease: self.lease.take(), value: Kept::There(spill) })
    }
}

impl Drop for Staged {
    /// Its pages are given back.
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.db.inner.let_go(lease);
        }
    }
}

/// Where a sealed value is.
enum Kept {
    /// Here, as it is short enough for a cell.
    Here(Vec<u8>),
    /// In pages of its own, synced.
    There(Spill),
}

/// A staged value, synced and hashed, to be linked by a write ([`Tx::link`]). Let go unlinked, its pages are given
/// back; linked, the commit that links them ends their lease.
pub struct Sealed {
    db: Db,
    lease: Option<Lease>,
    value: Kept,
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let len = match &self.value {
            Kept::Here(bytes) => bytes.len() as u64,
            Kept::There(spill) => spill.len,
        };
        f.debug_struct("Sealed").field("len", &len).finish_non_exhaustive()
    }
}

impl Drop for Sealed {
    /// Its pages are given back, if no commit linked them.
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            self.db.inner.let_go(lease);
        }
    }
}

/// What is left of a wait that ends at `until`, as the kernel is given it: the system's clock, in whole milliseconds,
/// which the kernel reads rounded down, so that its time can run out up to one sooner than this one's. What is left is
/// rounded up and one more is given, so the kernel's never runs out first and it answers none only once the time has
/// gone by here too: then a part of a millisecond is never a wait of none. Nothing once nothing is left, and the most
/// there is for a wait with no end.
fn milliseconds_left(until: Option<Instant>, now: Instant) -> u64 {
    until.map_or(u64::MAX, |until| {
        let left = until.saturating_duration_since(now);
        match left.is_zero() {
            true => 0,
            false => u64::try_from(left.as_nanos().div_ceil(1_000_000)).map_or(u64::MAX, |n| n.saturating_add(1)),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is left of a wait is rounded up to the millisecond and given one more, never none while anything is left,
    /// and none once the time has gone by.
    #[test]
    fn what_is_left_of_a_wait_is_rounded_up_and_one_more_and_none_once_it_has_gone_by() {
        let now = Instant::now();
        let after = |nanos: u64| Some(now + Duration::from_nanos(nanos));
        assert_eq!(milliseconds_left(after(1), now), 2, "a nanosecond is a millisecond, and one more");
        assert_eq!(milliseconds_left(after(999_999), now), 2);
        assert_eq!(milliseconds_left(after(1_000_000), now), 2);
        assert_eq!(milliseconds_left(after(1_000_001), now), 3);
        assert_eq!(milliseconds_left(after(0), now), 0, "nothing left");
        assert_eq!(milliseconds_left(Some(now), now + Duration::from_millis(5)), 0, "gone by");
        assert_eq!(milliseconds_left(None, now), u64::MAX, "no end");
    }

    /// What the kernel refuses, as a caller of the door is told it: each refusal it acts on by a variant of its own, a
    /// file the system refused by the kind of error, and the rest as what it was.
    #[test]
    fn a_caller_is_told_each_refusal_it_acts_on_apart() {
        let damaged = |why| tree::Error::Store(store::Error::NotADatabase(why));
        let found = |error: store::Error| Error::Damaged(Refused(commit::Error::Tree(tree::Error::Store(error))));
        let ragged = store::Error::Ragged { file: 5, page: 4096 };
        let told: [(commit::Error, Error); 20] = [
            (commit::Error::Unknown, Error::Unknown),
            (commit::Error::NoLease, Error::NoLease),
            (commit::Error::TooLarge, Error::TooLarge),
            (commit::Error::Expired, Error::Expired),
            (commit::Error::Poisoned, Error::Poisoned),
            (commit::Error::Changed, Error::Changed),
            (commit::Error::Tree(tree::Error::WriteOpen), Error::WriteOpen),
            (commit::Error::Tree(tree::Error::TreeThere), Error::TreeThere),
            (commit::Error::Tree(tree::Error::OutOfOrder), Error::OutOfOrder),
            (commit::Error::Tree(tree::Error::CursorMoved), Error::CursorMoved),
            (commit::Error::Tree(damaged(Malformed::NotADataFile)), Error::NotHardwood),
            (commit::Error::Tree(damaged(Malformed::UnknownVersion(9))), Error::UnknownVersion { version: 9 }),
            (
                commit::Error::Tree(damaged(Malformed::PageSize(3))),
                found(store::Error::NotADatabase(Malformed::PageSize(3))),
            ),
            (commit::Error::Tree(tree::Error::Store(ragged)), found(ragged)),
            (commit::Error::Tree(tree::Error::Store(store::Error::Poisoned)), found(store::Error::Poisoned)),
            (commit::Error::System(Fault::Full), Error::Full),
            (commit::Error::Tree(tree::Error::Store(store::Error::System(Fault::Full))), Error::Full),
            (commit::Error::System(Fault::Io(2)), Error::Io(std::io::ErrorKind::NotFound)),
            (
                commit::Error::Tree(tree::Error::Store(store::Error::System(Fault::Io(2)))),
                Error::Io(std::io::ErrorKind::NotFound),
            ),
            (commit::Error::NotLeased, Error::Other(Refused(commit::Error::NotLeased))),
        ];
        for (refused, door) in told {
            assert_eq!(Error::from(refused), door, "{refused:?}");
        }
        let other = Error::from(tree::Error::NoSuchMark);
        assert_eq!(other, Error::Other(Refused(commit::Error::Tree(tree::Error::NoSuchMark))));
        assert_eq!(other.to_string(), commit::Error::Tree(tree::Error::NoSuchMark).to_string(), "it says what it was");
        let damaged = Error::from(tree::Error::Store(ragged)).to_string();
        let said = commit::Error::Tree(tree::Error::Store(ragged)).to_string();
        assert!(damaged.ends_with(&said), "it says what was found: {damaged}");
    }
}
