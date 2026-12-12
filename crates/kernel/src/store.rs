//! The page store: the data file as numbered pages.
//!
//! Everything above this asks for a page by its number and is handed the page's bytes, in memory. It never sees
//! the file. The store is where it is decided whether a page is to be believed, where new pages are given their
//! places, and where they are written.
//!
//! **A read does not need the store to itself.** Reading takes `&self`: the file, the header, and what has been
//! believed of each page, in cells, since a store is one thread's. The pages a reader has read are its own, in a
//! [`Kept`] it passes in, so no two readers share anything they write to. What changes the file takes `&mut self`.
//!
//! **A page is believed by what it holds.** A page read from the file is held to its own checksum, and the store
//! keeps what it summed whole there: the checksum the page carried and its stamp. A read is spared the sum only
//! where its parent names that checksum and that stamp, which is two compares. A page number is used again once
//! what was in it is freed, and a page written at it is another commit's, with another stamp: it is summed when it
//! is first read, whatever was believed of the number before. A read with no parent, a commit's root, is summed every
//! time. What a parent says of a child, its checksum and its stamp, is held against the child's header on every read
//! that gives them: that is what tells a page left at its earlier content, whose own checksum is right.
//!
//! **What a store laid it does not hold to its structure again.** The pass over a page's every cell, made once for
//! as long as the page is believed, is spared for a leaf or a branch this store's own build laid and wrote
//! ([`Store::laid`], W26). The store notes the checksum and the stamp of the bytes laid, believes nothing of the page
//! by it, and reads and sums the file as for any page: where the page carries both, the bytes are, up to the sum,
//! the ones laid, which were well formed. What is given up is a page forged beneath the store to that checksum and
//! that stamp: it is believed well formed by the store that laid the page it replaced. A reading store notes nothing.
//!
//! **A page kept is not the file.** The bytes a reader kept for a number may be an earlier page's. One that is not
//! the child its parent has is therefore no damage: it is read from the file again. Only a page fresh from the file
//! that is not whole, or is not the child, is damage.
//!
//! **Damage poisons a writer's store, and no reading store.** The read answers [`Error::Damaged`] or
//! [`Error::NotTheChild`]. In a store a tree is written through, every call after it answers [`Error::Poisoned`]:
//! what the write builds next rests on what it read, and what is damaged is not written over, since the store writes
//! nothing more. A store a hold's readers share ([`Store::reading`]) is poisoned by nothing: a reader builds
//! nothing, a page that fails its sum is never believed, and what is believed is of bytes summed whole, which stays
//! so whatever the page holds later. So a damaged page refuses the reads that reach it and no others, and whether a
//! reader is answered the damage or that it expired is its check's to say, after the read. It is the answer a fault
//! under a read gives, and it is never a panic.
//!
//! **A reading store's end follows the file.** It is opened once for a process's attachment, and other processes
//! grow the file after. A read at or past the end it knew measures the file and raises the end, never lowering it. A
//! read of a page the file no longer holds, cut short since, is answered as damage is.
//!
//! **Pages are given their places in runs.** [`Store::take`] gives so many pages one after another. At this
//! stage it gives them from the end of the file, which grows a chunk at a time; the free extents it will take
//! them from, and the rule for which, arrive with the code that frees pages.
//!
//! **A call the system refuses has changed nothing**, in the file or here, and may be made again. A page the
//! system would not write is still to be written; pages taken and never written are pages nothing refers to.
//!
//! **A file whose first page is all zeros is a database not yet made.** Making one grows the file and then writes
//! its header, and a refusal or a crash between the two leaves exactly that file. So [`Store::create`] takes an
//! empty file or such a one and comes out the same however often it is made again, and [`Store::open`] says of
//! one that it is not yet made, which is not the same as not being a database.

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
#[cfg(debug_assertions)]
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;

use hardwood_format::file::{self, Database};
use hardwood_format::page;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};

use crate::system::{Fault, File};

/// Why the store did not do what was asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[cfg_attr(
    not(debug_assertions),
    allow(
        clippy::manual_non_exhaustive,
        reason = "`Quiet` is made only where debug assertions are, and is in every build"
    )
)]
pub enum Error {
    /// The system refused. Nothing was changed, and the call may be made again.
    System(Fault),
    /// The file is not a data file this build can read, or not one at all.
    NotADatabase(Malformed),
    /// A file a database is to be made in already holds something.
    NotEmpty,
    /// The file is empty or begins with zeros: a database was to be made in it and has not been.
    NotYetMade,
    /// The file's length is not a whole number of its pages.
    Ragged {
        /// How long the file is.
        file: u64,
        /// How long its pages are.
        page: u32,
    },
    /// No such page has been given out: it is the file's first, or past every page there is.
    NoSuchPage(PageNumber),
    /// What was to be written is not one page long.
    NotAPage(usize),
    /// A page is not whole. The store is poisoned.
    Damaged {
        /// The page.
        page: PageNumber,
        /// What is wrong with it.
        why: Malformed,
    },
    /// A page is whole and is not the one its parent has: it carries another checksum or another stamp. The store
    /// is poisoned.
    NotTheChild {
        /// The page.
        page: PageNumber,
    },
    /// A page was found that is not to be believed, and nothing more is read or written.
    Poisoned,
    /// The database was made by a system that syncs and is opened by one that does not, or the other way: whether
    /// it syncs, design.md's `test_no_sync`, is chosen when a database is made. Nothing was read but the data file's
    /// header, and nothing written.
    TestNoSync {
        /// Whether the system the database was made by syncs.
        file_syncs: bool,
    },
    /// What only the file has was asked of a store kept quiet ([`Store::quiet`]): nothing was read, believed or
    /// kept. A build with debug assertions keeps a store quiet while a check of its own looks at what is in memory,
    /// and the check answers this to itself; nothing else ever does. It is in every build, made in none but one that
    /// checks itself, so that what matches every error matches the same in each: it is not to be put under a `cfg`.
    #[doc(hidden)]
    Quiet,
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Error {
        Error::System(fault)
    }
}

/// What a parent says of a child: the checksum the child's page carries, and its stamp.
pub type Expected = (u32, Seq);

/// What a store believes of a page: the checksum it carried and its stamp, when it was summed whole.
type Belief = (u32, Seq);

/// Nothing believed of a page: no page carries a stamp of no commit.
const NOTHING: Belief = (0, Seq::NONE);

/// How many pages' beliefs are made at once, the first time one of them is summed.
const RUN: usize = 64;

/// A run of pages: what is believed of each, a bit for each whose structure was held as it is believed, and a bit
/// for each that this store laid and has not summed from the file since (W26). Of such a page the first is not
/// yet a belief: it is the checksum and the stamp of the bytes the store laid, which were well formed, and nothing
/// is believed of the page until the file is summed.
type Run = ([Belief; RUN], u64, u64);

/// How many pages the file grows by when it has no room.
pub const GROWS_BY: u64 = 64;

/// Pages by their number, each found in a look or two: slots twice as many as the pages or more, a number's own
/// slot its bits mixed, and the next free one after it where its own is taken. A get looks for three or four pages
/// and an ordered map goes down a tree for each (R18).
///
/// A number taken out leaves no hole a look would stop at: what follows it and would not be found past the hole is
/// moved back into it.
#[derive(Debug, Default)]
struct Table {
    slots: Vec<Option<(u64, Rc<[u8]>)>>,
    len: usize,
}

impl Table {
    /// The slot `number` is looked for at first. The slots are a power of two.
    #[inline]
    fn home(&self, number: u64) -> usize {
        (number.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as usize & (self.slots.len() - 1)
    }

    /// Where `number` is, if it is here.
    #[inline]
    fn at(&self, number: u64) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut at = self.home(number);
        // No more looks than there are slots: half are free, so a look ends at a free one long before, and a table
        // that were full would be looked through once and no more.
        for _ in 0..self.slots.len() {
            match &self.slots[at] {
                None => return None,
                Some((kept, _)) if *kept == number => return Some(at),
                Some(_) => at = (at + 1) & mask,
            }
        }
        None
    }

    #[inline]
    fn get(&self, number: u64) -> Option<&Rc<[u8]>> {
        self.at(number).and_then(|at| self.slots[at].as_ref()).map(|(_, bytes)| bytes)
    }

    fn has(&self, number: u64) -> bool {
        self.at(number).is_some()
    }

    /// Put `bytes` at `number`, and say what was there.
    fn insert(&mut self, number: u64, bytes: Rc<[u8]>) -> Option<Rc<[u8]>> {
        if let Some(at) = self.at(number) {
            return self.slots[at].replace((number, bytes)).map(|(_, had)| had);
        }
        if (self.len + 1) * 2 > self.slots.len() {
            let old = core::mem::take(&mut self.slots);
            self.slots = (0..(old.len() * 2).max(16)).map(|_| None).collect();
            for (number, bytes) in old.into_iter().flatten() {
                self.place(number, bytes);
            }
        }
        self.place(number, bytes);
        self.len += 1;
        None
    }

    /// Put a number that is not here in the first free slot from its own: there is one, the slots being half free.
    fn place(&mut self, number: u64, bytes: Rc<[u8]>) {
        let mask = self.slots.len() - 1;
        let mut at = self.home(number);
        for _ in 0..self.slots.len() {
            if self.slots[at].is_none() {
                self.slots[at] = Some((number, bytes));
                return;
            }
            at = (at + 1) & mask;
        }
        debug_assert!(false, "a table with no free slot: {} pages in {} slots", self.len, self.slots.len());
    }

    /// Take out what is at `number`, and say what it was.
    fn remove(&mut self, number: u64) -> Option<Rc<[u8]>> {
        let at = self.at(number)?;
        let (_, bytes) = self.slots[at].take()?;
        self.len -= 1;
        let mask = self.slots.len() - 1;
        // A slot after the hole is moved back into it unless its own slot lies between the two: then a look for it
        // never comes to the hole.
        let (mut hole, mut next) = (at, (at + 1) & mask);
        for _ in 0..self.slots.len() {
            let Some((kept, _)) = &self.slots[next] else { return Some(bytes) };
            let home = self.home(*kept);
            if (next.wrapping_sub(home) & mask) >= (next.wrapping_sub(hole) & mask) {
                self.slots[hole] = self.slots[next].take();
                hole = next;
            }
            next = (next + 1) & mask;
        }
        debug_assert!(false, "a table with no free slot: {} pages in {} slots", self.len, self.slots.len());
        Some(bytes)
    }

    /// Take out every page: the slots stay.
    fn clear(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
        self.len = 0;
    }
}

/// The pages a reader has read, which are its own: so many leaves and so many branches, each kept apart from the
/// other, and of each the one brought in longest ago going first. Kept together, the leaves of a tree wider than
/// what is kept would push out the branches over them, and a read would copy a branch again at every leaf (R11).
#[derive(Debug)]
pub struct Kept {
    pages: Table,
    /// The numbers of the pages kept that are not branches, in the order they were brought in.
    order: VecDeque<u64>,
    /// The numbers of the branches kept, in the order they were brought in.
    above: VecDeque<u64>,
    /// How many pages that are not branches are kept, and how many branches.
    keeps: usize,
    above_keeps: usize,
}

/// How many pages that are not branches a database keeps in memory.
pub const KEEPS: usize = 256;

/// How many branches a database keeps in memory, 4 MiB of pages of 4 KiB. A branch is over some seventy pages, so
/// these are the branches of a tree of some 70,000 leaves, and under a tree no wider a read copies its leaf out of
/// the file and no branch. Under a wider one it copies a branch for the share of them not kept.
pub const KEEPS_ABOVE: usize = 1024;

impl Default for Kept {
    /// What a database keeps: [`KEEPS`] pages that are not branches, and [`KEEPS_ABOVE`] that are.
    fn default() -> Kept {
        Kept { above_keeps: KEEPS_ABOVE, ..Kept::new(KEEPS) }
    }
}

impl Kept {
    /// Room for `keeps` branches, and for `keeps` pages that are not.
    #[must_use]
    pub fn new(keeps: usize) -> Kept {
        Kept { pages: Table::default(), order: VecDeque::new(), above: VecDeque::new(), keeps, above_keeps: keeps }
    }

    /// Whether a page is kept at `number`: the page that was read there, which may have been used again since.
    #[must_use]
    pub fn has(&self, number: PageNumber) -> bool {
        self.pages.has(number.get())
    }

    /// Keep the page at `number` no longer: what is read at it next is read from the file. It is for a page read
    /// with no parent to say what it is, a commit's root, where what was kept may be an earlier page at the number.
    ///
    /// Its number goes out of the order too. What is kept is lent from one snapshot to the next, and each begin
    /// forgets the root and keeps it again: a number left in the order would be one more at every begin, and
    /// would later be taken for the oldest and push out the page then kept at it.
    pub fn forget(&mut self, number: PageNumber) {
        if let Some(bytes) = self.pages.remove(number.get()) {
            let order = if is_a_branch(&bytes) { &mut self.above } else { &mut self.order };
            if let Some(at) = order.iter().rposition(|kept| *kept == number.get()) {
                order.remove(at);
            }
        }
    }

    /// Keep no page any longer, and as many from now on as before.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.order.clear();
        self.above.clear();
    }

    /// How many page numbers are in the orders the pages were brought in: as many as the pages kept.
    #[must_use]
    pub fn numbers(&self) -> usize {
        self.order.len() + self.above.len()
    }

    fn keep(&mut self, number: u64, bytes: Rc<[u8]>) {
        let branch = is_a_branch(&bytes);
        // A page kept at the number before is an earlier page, replaced: its number leaves the order it was in,
        // which is the other one if the number was a leaf's and is a branch's now.
        if let Some(earlier) = self.pages.insert(number, bytes) {
            let order = if is_a_branch(&earlier) { &mut self.above } else { &mut self.order };
            if let Some(at) = order.iter().rposition(|kept| *kept == number) {
                order.remove(at);
            }
        }
        let (order, keeps) = if branch { (&mut self.above, self.above_keeps) } else { (&mut self.order, self.keeps) };
        order.push_back(number);
        while order.len() > keeps {
            match order.pop_front() {
                Some(oldest) => self.pages.remove(oldest),
                None => break,
            };
        }
    }
}

/// Whether a page's header says it is a branch. Anything else, a page with no header a reader can make out
/// among it, is kept with the leaves.
fn is_a_branch(bytes: &[u8]) -> bool {
    page::Header::read(bytes).is_ok_and(|header| header.kind == page::Kind::Branch)
}

/// The data file as numbered pages.
#[derive(Debug)]
pub struct Store<F: File> {
    file: F,
    header: file::Header,
    /// How many pages the file has room for, as this process last knew: the file may be longer, and under the writer lock,
    /// once it is measured, it is no shorter.
    room: u64,
    /// How long the file is, in bytes, where this process knows it exactly: since it last asked ([`Store::measure`]),
    /// by its own grows and cuts. None where a grow or cut was refused, which leaves the file as long as the system
    /// left it, and before it first asks (W11).
    length: Option<u64>,
    /// The first page that has never been given out. A reading store's follows the file.
    next: Cell<u64>,
    /// What was summed whole of each page, by runs of [`RUN`] pages, a run made when one of its pages is first
    /// summed: a store that believes nothing has eight bytes for each run, and one that believes a page sixteen more.
    /// With each run, a bit for each of its pages: whether the page, as it was summed, has been held to its structure
    /// since ([`Store::structure_held`]).
    believed: RefCell<Vec<Option<Box<Run>>>>,
    /// Whether the store is one a hold's readers share: it poisons nothing, and its end follows the file.
    reading: bool,
    poisoned: AtomicBool,
    /// How many pages have been copied out of the file: a read that found the page kept in memory is not one.
    read: AtomicU64,
    /// How many bytes have been copied out of the file, in whole pages and in parts of them.
    bytes: AtomicU64,
    /// How many pages have been held to their structure: a read that found it held already is not one.
    held: AtomicU64,
    /// How many pages it laid were spared that pass when they were read back.
    spared: AtomicU64,
    /// Whether the store is kept quiet: [`Store::quiet`].
    #[cfg(debug_assertions)]
    quiet: Arc<AtomicBool>,
}

/// A store kept quiet for as long as this is held, and no longer, however what holds it ends.
#[cfg(debug_assertions)]
#[must_use]
pub struct Quieted(Arc<AtomicBool>);

#[cfg(debug_assertions)]
impl Drop for Quieted {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// The store a tree reads through: its own, which a write goes through too, or one its hold's readers share,
/// which is only read.
#[derive(Debug)]
pub enum Access<F: File> {
    /// The tree's own.
    Own(Store<F>),
    /// A reading store ([`Store::reading`]) the hold's readers share.
    Shared(Rc<Store<F>>),
}

impl<F: File> core::ops::Deref for Access<F> {
    type Target = Store<F>;

    fn deref(&self) -> &Store<F> {
        match self {
            Access::Own(store) => store,
            Access::Shared(store) => store,
        }
    }
}

/// Whether every byte is zero.
fn is_zeros(bytes: &[u8]) -> bool {
    bytes.iter().all(|byte| *byte == 0)
}

impl<F: File> Store<F> {
    /// Make a database in a file that holds none: an empty one, or one whose first page is all zeros, which is
    /// what a making that was cut short leaves.
    ///
    /// # Errors
    ///
    /// [`Error::NotEmpty`] if the file's first page holds anything, [`Error::NotADatabase`] if `page_size` is not
    /// one, and [`Error::System`] if the system refused: it is then made again, and comes out the same. Its header
    /// says whether the file syncs ([`File::syncs`]).
    pub fn create(mut file: F, page_size: u32, database: Database) -> Result<Store<F>, Error> {
        let header = file::Header::new(page_size, database).map_err(Error::NotADatabase)?.made_by(file.syncs());
        let mut first = vec![0; (file.len().min(u64::from(page_size))) as usize];
        file.copy_out(0, &mut first)?;
        if !is_zeros(&first) {
            return Err(Error::NotEmpty);
        }
        let least = GROWS_BY * u64::from(page_size);
        if file.len() < least {
            file.grow(least)?;
        }
        if !file.len().is_multiple_of(u64::from(page_size)) {
            return Err(Error::Ragged { file: file.len(), page: page_size });
        }
        file.write(0, &header.to_bytes())?;
        let room = file.len() / u64::from(page_size);
        Ok(Store::over(file, header, room, 1))
    }

    /// Open the database a file holds.
    ///
    /// # Errors
    ///
    /// [`Error::NotYetMade`] if the file is empty or begins with zeros where a header would be;
    /// [`Error::NotADatabase`] if its first bytes are not a header this build can read; [`Error::Ragged`] if it
    /// is not a whole number of pages long; and [`Error::System`] if the system refused.
    pub fn open(file: F) -> Result<Store<F>, Error> {
        let mut bytes = [0; file::Header::BYTES];
        let has = file.len().min(bytes.len() as u64) as usize;
        file.copy_out(0, &mut bytes[..has])?;
        if is_zeros(&bytes[..has]) {
            return Err(Error::NotYetMade);
        }
        let header = file::Header::from_bytes(&bytes[..has]).map_err(Error::NotADatabase)?;
        let page = header.page_size();
        if !file.len().is_multiple_of(u64::from(page)) {
            return Err(Error::Ragged { file: file.len(), page });
        }
        let room = file.len() / u64::from(page);
        // Every page the file has may be a tree's: which are is the journal's to say.
        Ok(Store::over(file, header, room, room))
    }

    /// Open the database a file holds as a store a hold's readers share, for as long as the process is attached:
    /// it is read and never written, damage poisons nothing of it, and its end follows the file.
    ///
    /// # Errors
    ///
    /// As [`Store::open`].
    pub fn reading(file: F) -> Result<Store<F>, Error> {
        Ok(Store { reading: true, ..Store::open(file)? })
    }

    /// Whether the database `file` holds was made by a system that syncs as `file`'s does ([`File::syncs`]), read
    /// from its header alone, before anything else of the database is read or written. Of a file that holds no
    /// database, or none this build reads, nothing is said: an open refuses it for what it is.
    ///
    /// # Errors
    ///
    /// [`Error::TestNoSync`] if it was not; [`Error::System`] if the system refused.
    pub fn syncs_as_made(file: &F) -> Result<(), Error> {
        let mut bytes = [0; file::Header::BYTES];
        let has = file.len().min(bytes.len() as u64) as usize;
        file.copy_out(0, &mut bytes[..has])?;
        match file::Header::from_bytes(&bytes[..has]) {
            Ok(header) if header.syncs() != file.syncs() => Err(Error::TestNoSync { file_syncs: header.syncs() }),
            _ => Ok(()),
        }
    }

    fn over(file: F, header: file::Header, room: u64, next: u64) -> Store<F> {
        Store {
            file,
            header,
            room,
            length: None,
            next: Cell::new(next),
            believed: RefCell::new(Vec::new()),
            reading: false,
            poisoned: AtomicBool::new(false),
            read: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            held: AtomicU64::new(0),
            spared: AtomicU64::new(0),
            #[cfg(debug_assertions)]
            quiet: Arc::new(AtomicBool::new(false)),
        }
    }

    /// How many bytes a page is.
    #[must_use]
    pub fn page_size(&self) -> usize {
        self.header.page_size() as usize
    }

    /// Which database this is.
    #[must_use]
    pub fn database(&self) -> Database {
        self.header.database()
    }

    /// The first page that has never been given out: every page before it but the file's first may be read.
    #[must_use]
    pub fn end(&self) -> u64 {
        self.next.get()
    }

    /// Whether a page was found that is not to be believed.
    #[must_use]
    pub fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Relaxed)
    }

    /// The file, for a check to look at what was asked of it.
    #[must_use]
    pub fn file(&self) -> &F {
        &self.file
    }

    /// The file, for a check to say what the system refuses next.
    pub fn file_mut(&mut self) -> &mut F {
        &mut self.file
    }

    fn live(&self) -> Result<(), Error> {
        if self.is_poisoned() { Err(Error::Poisoned) } else { Ok(()) }
    }

    /// Keep the store quiet while what is answered is held: a page it holds in memory is answered as it is, and
    /// anything only the file has is [`Error::Quiet`], with nothing read, believed or kept and nothing in memory
    /// moved. Nothing may be written while it is. It is for a check that is to look and not to act: a build that
    /// checks itself asks the system for no more than one that does not.
    #[cfg(debug_assertions)]
    pub fn quiet(&self) -> Quieted {
        assert!(!self.quiet.swap(true, Ordering::Relaxed), "a store is kept quiet once at a time");
        Quieted(Arc::clone(&self.quiet))
    }

    /// [`Error::Quiet`] if the store is kept quiet.
    fn asks(&self) -> Result<(), Error> {
        #[cfg(debug_assertions)]
        if self.quiet.load(Ordering::Relaxed) {
            return Err(Error::Quiet);
        }
        Ok(())
    }

    /// That the store is not kept quiet, where something is to be written or changed.
    fn acts(&self) {
        #[cfg(debug_assertions)]
        assert!(!self.quiet.load(Ordering::Relaxed), "nothing is written to a store kept quiet");
    }

    fn within(&self, page: PageNumber, pages: u64) -> Result<u64, Error> {
        let number = page.get();
        let end = number.checked_add(pages).ok_or(Error::NoSuchPage(page))?;
        if self.reading && end > self.next.get() {
            // Another process has given out pages since the end was known, and grown the file to hold them. The end
            // raised to is the file's and not a commit's: a reading store has no commit's end, since its trees have
            // no space; a live reader reaches only pages its snapshot's parents name, which lie within the end of the
            // commit it reads; an expired one is answered so by its check, whatever it read; and one measure serves
            // every later commit up to the file's length. Each store a read opened before stores were shared opened at
            // the file's length too.
            self.next.set(self.next.get().max(self.file.len() / self.page_size() as u64));
        }
        match number >= 1 && end <= self.next.get() {
            true => Ok(number * self.page_size() as u64),
            false => Err(Error::NoSuchPage(page)),
        }
    }

    /// What was summed whole of a page, if anything was.
    fn belief(&self, number: u64) -> Belief {
        let believed = self.believed.borrow();
        let run = believed.get(number as usize / RUN).and_then(Option::as_ref);
        // Of a page laid and not yet summed from the file, nothing is believed.
        run.map_or(NOTHING, |run| {
            let nth = number as usize % RUN;
            if run.2 & (1 << nth) == 0 { run.0[nth] } else { NOTHING }
        })
    }

    fn believe(&self, number: u64, belief: Belief) {
        let mut believed = self.believed.borrow_mut();
        let at = number as usize / RUN;
        if belief == NOTHING && believed.get(at).is_none_or(Option::is_none) {
            return;
        }
        if believed.len() <= at {
            believed.resize_with(at + 1, || None);
        }
        // What was held of its structure was held of the bytes believed before, and goes with them. A page summed
        // again that carries what it carried is believed as it was: a commit's root is, at every snapshot's begin.
        let run = believed[at].get_or_insert_with(|| Box::new(([NOTHING; RUN], 0, 0)));
        let (nth, bit) = (number as usize % RUN, 1 << (number as usize % RUN));
        if run.2 & bit != 0 {
            // What this store laid here, summed from the file now. Where the file carries the checksum and the stamp
            // of the bytes laid, they are, up to the sum, those bytes, which were well formed: the page is believed
            // with its structure held, and the pass is spared. Anything else is believed as any page summed is.
            run.2 &= !bit;
            if belief != NOTHING && run.0[nth] == belief {
                run.1 |= bit;
                self.spared.fetch_add(1, Ordering::Relaxed);
                return;
            }
            run.0[nth] = NOTHING;
        }
        if run.0[nth] != belief {
            run.0[nth] = belief;
            run.1 &= !bit;
        }
    }

    /// Note of a page this store has just written that its bytes, which it laid, are well formed: a leaf or a
    /// branch, by the checksum and the stamp it carries. Nothing is believed of the page by it, and a reading store
    /// notes nothing.
    fn lay(&self, number: u64, laid: Belief) {
        if self.reading || laid == NOTHING {
            return;
        }
        let mut believed = self.believed.borrow_mut();
        let at = number as usize / RUN;
        if believed.len() <= at {
            believed.resize_with(at + 1, || None);
        }
        let run = believed[at].get_or_insert_with(|| Box::new(([NOTHING; RUN], 0, 0)));
        let (nth, bit) = (number as usize % RUN, 1 << (number as usize % RUN));
        run.0[nth] = laid;
        run.1 &= !bit;
        run.2 |= bit;
    }

    /// How many pages this store laid and has not read back since: no more than the file has pages, a note being a
    /// bit of the page's own place in what is believed, and gone when the page is read, written again, or forgotten.
    #[must_use]
    pub fn laid_unread(&self) -> u64 {
        self.believed.borrow().iter().flatten().map(|run| u64::from(run.2.count_ones())).sum()
    }

    /// Whether the page is believed as `expected`: summed whole, by this store, when it carried that checksum and
    /// that stamp. Then the checksum it carries is the checksum of its bytes, and summing it again says nothing new.
    #[must_use]
    pub fn is_believed(&self, page: PageNumber, expected: Expected) -> bool {
        self.belief(page.get()) == expected
    }

    /// Whether the page summed whole as `expected` has been held to its structure since
    /// ([`Store::hold_structure`]): then the pass over its every cell that holds it so is not made again, for as
    /// long as that is what is believed of the page. It is as a sum spared: said of the bytes that were summed.
    #[must_use]
    pub fn structure_held(&self, page: PageNumber, expected: Expected) -> bool {
        let number = page.get();
        let believed = self.believed.borrow();
        let run = believed.get(number as usize / RUN).and_then(Option::as_ref);
        run.is_some_and(|run| {
            let nth = number as usize % RUN;
            run.0[nth] == expected && run.1 & (1 << nth) != 0 && run.2 & (1 << nth) == 0
        })
    }

    /// Say the page summed whole as `expected` was held to its structure, by whoever reads it as what it is: a
    /// tree its leaf or its branch. Nothing is said of a page believed to be anything else, or of which nothing is.
    pub fn hold_structure(&self, page: PageNumber, expected: Expected) {
        let number = page.get();
        let mut believed = self.believed.borrow_mut();
        if let Some(run) = believed.get_mut(number as usize / RUN).and_then(Option::as_mut) {
            let nth = number as usize % RUN;
            if run.0[nth] == expected && run.2 & (1 << nth) == 0 {
                run.1 |= 1 << nth;
                self.held.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Believe no page: each is held to its checksum again the next time it is read from the file. It is for a
    /// check, which has no other way to a store that has read nothing until a database can be opened again.
    pub fn forget(&self) {
        self.believed.borrow_mut().clear();
    }

    /// Damage found: a writer's store is poisoned by it, and a reading store by nothing.
    fn damaged<T>(&self, error: Error) -> Result<T, Error> {
        if !self.reading {
            self.poisoned.store(true, Ordering::Relaxed);
        }
        Err(error)
    }

    /// Whether `bytes` is the child a parent says: it carries that checksum and that stamp.
    fn is_the_child(bytes: &[u8], (checksum, stamp): Expected) -> Result<bool, Malformed> {
        let header = page::Header::read(bytes)?;
        let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(carried == checksum && header.stamp == stamp)
    }

    /// Whether `head`, the bytes a page begins with, are those of the page `expected` says: its header carries the
    /// checksum and the stamp its parent has for it.
    #[must_use]
    pub fn begins_as(head: &[u8], expected: Expected) -> bool {
        Store::<F>::is_the_child(head, expected) == Ok(true)
    }

    /// Bytes of the page at `page`, from `from` bytes into it and as many as `into` is long, copied out of the
    /// file: a part of a page, for a read that looks at parts of one and does not copy it whole (R13). Nothing is
    /// summed, believed or kept, and the bytes are held to nothing: it is for a page whose structure is held
    /// ([`Store::structure_held`]) and whose header, read this way first, is still the child's
    /// ([`Store::begins_as`]).
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`]; [`Error::System`]; and [`Error::Damaged`] where a reading store finds the file no
    /// longer holds the page.
    ///
    /// # Panics
    ///
    /// If the part does not lie within a page.
    pub fn part(&self, page: PageNumber, from: usize, into: &mut [u8]) -> Result<(), Error> {
        self.live()?;
        let at = self.within(page, 1)?;
        assert!(from + into.len() <= self.page_size(), "{} bytes from {from} are past a page", into.len());
        self.asks()?;
        match self.file.copy_out(at + from as u64, into) {
            Err(Fault::PastTheEnd { .. }) if self.reading => {
                return self.damaged(Error::Damaged { page, why: Malformed::OutOfPage });
            }
            copied => copied?,
        }
        self.bytes.fetch_add(into.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// The bytes of a page, held to what its parent says of it if `expected` is given. `kept` is the reader's
    /// own: the page is taken from it if it is there and is the child, and put into it if it was read. A page read
    /// from the file is summed unless `expected` is what was summed whole there before.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`]; [`Error::System`], with nothing changed; and, poisoning a store that is not a reading
    /// one, [`Error::Damaged`] for a page from the file that is not whole, or that a reading store finds the file
    /// no longer holds, and [`Error::NotTheChild`] for one from the file that is whole and is not what `expected`
    /// says.
    pub fn page(&self, kept: &mut Kept, page: PageNumber, expected: Option<Expected>) -> Result<Rc<[u8]>, Error> {
        self.live()?;
        let at = self.within(page, 1)?;
        let number = page.get();
        // A page kept that is not the child is an earlier page of this number, which has been used again since it
        // was kept: what is kept of it is replaced by what is read now.
        if let Some(bytes) = kept.pages.get(number)
            && expected.is_none_or(|expected| Store::<F>::is_the_child(bytes, expected) == Ok(true))
        {
            return Ok(Rc::clone(bytes));
        }
        self.asks()?;
        // One allocation, and the page copied into it once (R7): the counted slice is made first and filled where
        // it lies.
        let mut bytes: Rc<[u8]> = core::iter::repeat_n(0, self.page_size()).collect();
        let into = Rc::get_mut(&mut bytes).expect("nothing else has it yet");
        match self.file.copy_out(at, into) {
            // Cut short since the reading store's end was raised: a live reader never reaches a page cut off.
            Err(Fault::PastTheEnd { .. }) if self.reading => {
                return self.damaged(Error::Damaged { page, why: Malformed::OutOfPage });
            }
            copied => copied?,
        }
        self.read.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        if expected.is_none_or(|expected| self.belief(number) != expected) {
            if let Err(why) = page::check_by(&bytes, |before, input| self.file.crc32c(before, input)) {
                return self.damaged(Error::Damaged { page, why });
            }
            let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let stamp = page::Header::read(&bytes).expect("a page summed whole has a header").stamp;
            self.believe(number, (carried, stamp));
        }
        if let Some(expected) = expected {
            match Store::<F>::is_the_child(&bytes, expected) {
                Ok(true) => {}
                Ok(false) => return self.damaged(Error::NotTheChild { page }),
                Err(why) => return self.damaged(Error::Damaged { page, why }),
            }
        }
        kept.keep(number, Rc::clone(&bytes));
        Ok(bytes)
    }

    /// How many pages have been copied out of the file since the store was opened: what a read that seeks costs
    /// against one that walks, which a page kept in memory does not count toward.
    #[must_use]
    pub fn pages_read(&self) -> u64 {
        self.read.load(Ordering::Relaxed)
    }

    /// How many bytes have been copied out of the file since the store was opened, in whole pages
    /// ([`Store::page`]) and in parts of them ([`Store::part`]): what a read brings into memory to answer.
    #[must_use]
    pub fn bytes_copied(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }

    /// How many times a page has been held to its structure since the store was opened
    /// ([`Store::hold_structure`]): once for each page as it is believed, however often it is searched.
    #[must_use]
    pub fn structures_held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// How many pages this store laid were spared the pass over their structure when they were read back (W26).
    #[must_use]
    pub fn structures_spared(&self) -> u64 {
        self.spared.load(Ordering::Relaxed)
    }

    /// Give out `pages` pages one after another, and say which is the first. Nothing is written.
    ///
    /// # Errors
    ///
    /// [`Error::System`] if the file had to grow and the system refused: nothing is then given out.
    pub fn take(&mut self, pages: u64) -> Result<PageNumber, Error> {
        self.acts();
        self.live()?;
        let end = self.next.get() + pages;
        let first = PageNumber::new(self.next.get()).filter(|_| end <= 1 << 48).ok_or(Error::System(Fault::Full))?;
        self.room_for(end)?;
        self.next.set(end);
        Ok(first)
    }

    /// Have the file hold pages up to `end`. Another process may have grown it further than this one knows, and
    /// further than any commit gives out (a write that spills takes pages a commit may not keep): the file is
    /// asked to grow only if it is still too short as it is now, and never to be shorter. The file grows only
    /// under the writer lock, so what it is asked here holds until the lock is let go: a write grows it, and so does a
    /// lease, and a fill into what is leased never needs to (`docs/design.md`, Giving space back).
    ///
    /// # Errors
    ///
    /// [`Error::System`] if the file had to grow and the system refused.
    pub fn room_for(&mut self, end: u64) -> Result<(), Error> {
        self.acts();
        if end <= self.room {
            return Ok(());
        }
        // What it knows, or asked once: the grow is handed it (W9), the lock held between, and once known it is known
        // until the lock is let go and as long after as nobody takes it (W11).
        let was = match self.length {
            Some(length) => length,
            None => self.file.len(),
        };
        self.length = Some(was);
        let mut room = self.room.max(was / self.page_size() as u64);
        if end > room {
            room = end.div_ceil(GROWS_BY) * GROWS_BY;
            let len = room * self.page_size() as u64;
            // Not known while the file is grown: a grow refused, or one that panics once the system has grown the
            // file, leaves the file as long as the system left it.
            self.length = None;
            self.file.grow_from(was, len)?;
            self.length = Some(len);
        }
        self.room = room;
        Ok(())
    }

    /// How many pages the file has room for, as this process last knew.
    #[must_use]
    pub fn room(&self) -> u64 {
        self.room
    }

    /// Have pages given out up to `end`, as what a commit wrote of the file's space says. The file is not made to
    /// hold them: what a commit reaches it holds, and what is free past where it was cut short is grown again by the
    /// write that takes it, under the writer lock. Grown here, by a process following a commit outside the lock, it
    /// could be set shorter than another process had just grown it.
    ///
    /// # Errors
    ///
    /// [`Fault::Full`] past what a page number holds.
    pub fn given_out(&mut self, end: u64) -> Result<(), Error> {
        self.acts();
        self.live()?;
        if end > 1 << 48 {
            return Err(Error::System(Fault::Full));
        }
        self.next.set(end);
        Ok(())
    }

    /// Take how long the file is now for how much room it has: under the writer lock, where another process that had it
    /// may have cut the file short since this one last knew.
    pub fn measure(&mut self) {
        self.acts();
        let length = self.file.len();
        self.room = length / self.page_size() as u64;
        self.length = Some(length);
    }

    /// Forget how long the file is: another process has held the writer lock since this one knew (W11).
    pub fn forget_length(&mut self) {
        self.length = None;
    }

    /// How long the file is, where this process knows it exactly without asking: since it last asked, by its own grows
    /// and cuts, none of them refused (W11). A taker of the writer lock that finds nobody has held it since this
    /// process did takes this and does not [`Store::measure`].
    #[must_use]
    pub fn length(&self) -> Option<u64> {
        self.length
    }

    /// Give the system back the room of `pages` pages from `first`, which read as zeros after: a hole punched, in pages
    /// nothing reads. The file is as long as it was.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`] if they were not all given out and within the file, and [`Error::System`] if the system
    /// refused, some of them then perhaps zero.
    pub fn punch(&mut self, first: PageNumber, pages: u64) -> Result<(), Error> {
        self.acts();
        self.live()?;
        let at = self.within(first, pages)?;
        let size = self.page_size() as u64;
        // What was believed of them is as a freed page's: a page used again is held to what its parent says of it.
        Ok(self.file.punch(at, pages * size)?)
    }

    /// Cut the file short at page `end`, under the writer lock: what is past it is gone, and none of it is anybody's.
    /// How far pages have been given out is as it was, and whoever takes one past the end grows the file again.
    ///
    /// # Errors
    ///
    /// [`Error::System`] if the system refused, or cuts no file short; the file is then as long as it was, or as long
    /// as the system left it, which is no shorter than `end`.
    pub fn cut(&mut self, end: u64) -> Result<(), Error> {
        self.acts();
        self.live()?;
        let len = end * self.page_size() as u64;
        // Not known while the file is cut, as while it is grown.
        self.length = None;
        self.file.cut(len)?;
        self.room = end;
        self.length = Some(len);
        Ok(())
    }

    /// Write a page that was given out. It is sealed already: the store writes what it is given. What a reader
    /// kept of that number is the reader's to find out is no longer the page, which it does by what the page's
    /// parent says.
    ///
    /// # Errors
    ///
    /// [`Error::NotAPage`], [`Error::NoSuchPage`], and [`Error::System`] with nothing changed.
    pub fn write(&mut self, page: PageNumber, bytes: &[u8]) -> Result<(), Error> {
        self.acts();
        self.live()?;
        if bytes.len() != self.page_size() {
            return Err(Error::NotAPage(bytes.len()));
        }
        let at = self.within(page, 1)?;
        self.room_for(page.get() + 1)?;
        // What is read back is held to its checksum again: it is the file that is believed, not what was meant. It
        // is forgotten before the write, so that a write refused part-way leaves nothing believed of the page either.
        self.believe(page.get(), NOTHING);
        self.file.write(at, bytes)?;
        Ok(())
    }

    /// Write pages one after another from `first` on, in one call: `bytes` is a whole number of them. Each is held to
    /// its checksum again when it is read back, as one written alone is.
    ///
    /// # Errors
    ///
    /// [`Error::NotAPage`] if `bytes` is not a whole number of pages; [`Error::NoSuchPage`] if they were not all
    /// given out; and [`Error::System`], which may leave some of them written.
    pub fn write_pages(&mut self, first: PageNumber, bytes: &[u8]) -> Result<(), Error> {
        self.acts();
        self.live()?;
        let size = self.page_size();
        if bytes.is_empty() || !bytes.len().is_multiple_of(size) {
            return Err(Error::NotAPage(bytes.len()));
        }
        let pages = (bytes.len() / size) as u64;
        let at = self.within(first, pages)?;
        self.room_for(first.get() + pages)?;
        // Forgotten before the write, as a page written alone is, so that one refused part-way leaves nothing believed.
        (first.get()..first.get() + pages).for_each(|page| self.believe(page, NOTHING));
        self.file.write(at, bytes)?;
        Ok(())
    }

    /// Note of a leaf or a branch this store's own build laid, and has just written, that its bytes are well formed
    /// (W26): `header` is the header of the page as it was written. The page is read from the file and summed when it is read back,
    /// as any page written is: where it then carries the checksum and the stamp noted, the pass that holds a page to
    /// its structure is spared, the bytes being, up to the sum, the ones laid. It is for a build's own leaves and
    /// branches and nothing else: a page written any other way is held to its structure when it is read. A reading
    /// store notes nothing.
    pub fn laid(&self, page: PageNumber, header: &[u8; page::Header::BYTES]) {
        let Ok(read) = page::Header::read(header) else { return };
        let carried = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        self.lay(page.get(), (carried, read.stamp));
    }

    /// Write bytes that lie in pages of their own, from `first` on: a big value, or the rest of a long key. What
    /// is left of the last page is zero.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`] if the pages they need were not all given out, and [`Error::System`]. A refusal
    /// part-way leaves some of the bytes written, in pages nothing refers to yet: the whole is written again.
    pub fn write_spilled(&mut self, first: PageNumber, bytes: &[u8]) -> Result<(), Error> {
        self.acts();
        self.live()?;
        let pages = (bytes.len() as u64).div_ceil(self.page_size() as u64);
        self.within(first, pages)?;
        self.room_for(first.get() + pages)?;
        self.fill(first, bytes)
    }

    /// As [`Store::write_spilled`], into pages the file holds already, outside the writer lock: the file is never grown
    /// here, since a lease made it hold them (`docs/design.md`, Giving space back).
    ///
    /// # Errors
    ///
    /// As [`Store::write_spilled`]; and [`Error::System`] if they are not all within the file.
    pub fn fill(&mut self, first: PageNumber, bytes: &[u8]) -> Result<(), Error> {
        self.acts();
        self.live()?;
        let page = self.page_size();
        let pages = (bytes.len() as u64).div_ceil(page as u64);
        let at = self.within(first, pages)?;
        // As for a page of a tree: what was believed of each page written is forgotten, before the write.
        (first.get()..first.get() + pages).for_each(|number| self.believe(number, NOTHING));
        let whole = bytes.len() - bytes.len() % page;
        if whole > 0 {
            self.file.write(at, &bytes[..whole])?;
        }
        if whole < bytes.len() {
            let mut last = vec![0; page];
            last[..bytes.len() - whole].copy_from_slice(&bytes[whole..]);
            self.file.write(at + whole as u64, &last)?;
        }
        Ok(())
    }

    /// Whether `bytes` bytes from the start of a page lie in pages that have been given out: asked before
    /// anything is made to hold them, so that what a page says is elsewhere is never believed further than the
    /// file goes.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`] if they do not.
    pub fn holds(&self, first: PageNumber, bytes: u64) -> Result<(), Error> {
        self.within(first, bytes.div_ceil(self.page_size() as u64)).map(|_| ())
    }

    /// Copy out bytes that lie in pages of their own from `first` on: `into.len()` of them, beginning `skip` bytes
    /// in. Whether they are what their hash says is for whoever has the hash.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`] if they do not lie within pages that were given out, and [`Error::System`].
    pub fn read_spilled(&self, first: PageNumber, skip: u64, into: &mut [u8]) -> Result<(), Error> {
        self.live()?;
        let page = self.page_size() as u64;
        let end = skip.checked_add(into.len() as u64).ok_or(Error::NoSuchPage(first))?;
        let at = self.within(first, end.div_ceil(page))?;
        self.asks()?;
        Ok(self.file.copy_out(at + skip, into)?)
    }

    /// Put on the medium everything written.
    ///
    /// # Errors
    ///
    /// [`Error::System`] if the system says it could not. What the kernel then does is the session's to say.
    pub fn sync(&mut self) -> Result<(), Error> {
        self.acts();
        self.live()?;
        Ok(self.file.sync()?)
    }
}

#[cfg(test)]
mod table {
    use alloc::collections::BTreeMap;
    use alloc::rc::Rc;
    use alloc::vec::Vec;

    use super::Table;

    /// A page that says what it is: the number it was put at and which put it was.
    fn page(number: u64, put: u64) -> Rc<[u8]> {
        [number.to_le_bytes(), put.to_le_bytes()].concat().into()
    }

    /// The table is held to an ordered map over puts, gets and takings-out drawn at random, of numbers few enough
    /// to be put again and taken out again, and of numbers whose own slots are one slot: after every one, each
    /// answers what the map answers, and every number the map has is found with the page last put at it.
    #[test]
    fn a_table_of_pages_answers_what_an_ordered_map_answers() {
        for (seed, numbers, crowded) in [(1u64, 40u64, false), (2, 700, false), (3, 3_000, false), (4, 300, true)] {
            let (mut table, mut map) = (Table::default(), BTreeMap::new());
            let mut state = seed;
            let mut draw = || {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                state >> 33
            };
            for put in 0..20_000u64 {
                // Crowded: numbers a multiple of 2^24 apart share their low bits after the mix's shift only in
                // part, and a run of them fills slots one after another.
                let number = if crowded { (draw() % numbers) << 24 } else { draw() % numbers };
                match draw() % 5 {
                    0 | 1 => assert_eq!(table.insert(number, page(number, put)), map.insert(number, page(number, put))),
                    2 => assert_eq!(table.remove(number), map.remove(&number), "{number} taken out at {put}"),
                    3 => assert_eq!(table.get(number), map.get(&number), "{number} looked for at {put}"),
                    _ => assert_eq!(table.has(number), map.contains_key(&number)),
                }
                assert_eq!(table.len, map.len());
                assert!(table.len * 2 <= table.slots.len(), "half the slots are free, at {put}");
                if put % 257 == 0 {
                    for (number, bytes) in &map {
                        assert_eq!(table.get(*number), Some(bytes), "{number} is kept, at {put}");
                    }
                    let held: Vec<u64> = table.slots.iter().flatten().map(|(number, _)| *number).collect();
                    assert_eq!(held.len(), map.len(), "no number is in two slots");
                    assert!(table.slots.is_empty() || table.slots.len().is_power_of_two());
                }
            }
            assert!(map.len() > 10, "the case kept few pages");
            table.clear();
            assert!(map.keys().all(|number| !table.has(*number)) && table.len == 0);
            assert_eq!(table.insert(7, page(7, 0)), None);
            assert_eq!(table.get(7), Some(&page(7, 0)));
        }
    }
}
