//! The page store: the data file as numbered pages.
//!
//! Everything above this asks for a page by its number and is handed the page's bytes, in memory. It never sees
//! the file. The store is where it is decided whether a page is to be believed, where new pages are given their
//! places, and where they are written.
//!
//! **A read does not need the store to itself.** Reading takes `&self`: the file, the header, and a bit for each
//! page that has been believed, which is an atomic. The pages a reader has read are its own, in a [`Kept`] it
//! passes in, so no two readers share anything they write to. What changes the file takes `&mut self`.
//!
//! **A page is believed once.** The first time a session reads a page from the file it is held to its own
//! checksum. What a parent says of a child, its checksum and its stamp, is held against the child's header on
//! every read that gives them, which is two compares: that is what tells a page left at its earlier content,
//! whose own checksum is right.
//!
//! **A page kept is not the file.** A page number is used again once what was in it is freed, so the bytes a
//! reader kept for a number may be an earlier page's. One that is not the child its parent has is therefore no
//! damage: it is dropped, the page is no longer believed, and it is read from the file again. Only a page fresh
//! from the file that is not whole, or is not the child, is damage.
//!
//! **Damage poisons the store.** The read answers [`Error::Damaged`] or [`Error::NotTheChild`], and every call
//! after it answers [`Error::Poisoned`]. It is the answer a fault under a read gives, and it is never a panic.
//! What is damaged is not written over, since the store writes nothing more.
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

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::collections::{BTreeMap, VecDeque};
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

/// How many pages the file grows by when it has no room.
pub const GROWS_BY: u64 = 64;

/// The pages a reader has read, which are its own: so many of them, the one brought in longest ago going first.
#[derive(Debug)]
pub struct Kept {
    pages: BTreeMap<u64, Rc<[u8]>>,
    order: VecDeque<u64>,
    keeps: usize,
}

impl Kept {
    /// Room for `keeps` pages.
    #[must_use]
    pub fn new(keeps: usize) -> Kept {
        Kept { pages: BTreeMap::new(), order: VecDeque::new(), keeps }
    }

    fn keep(&mut self, number: u64, bytes: Rc<[u8]>) {
        if self.pages.insert(number, bytes).is_none() {
            self.order.push_back(number);
        }
        while self.pages.len() > self.keeps {
            match self.order.pop_front() {
                Some(oldest) => self.pages.remove(&oldest),
                None => break,
            };
        }
    }
}

/// The data file as numbered pages.
#[derive(Debug)]
pub struct Store<F: File> {
    file: F,
    header: file::Header,
    /// How many pages the file has room for, as this process last knew: the file may be longer, and under the writer lock,
    /// once it is measured, it is no shorter.
    room: u64,
    /// The first page that has never been given out.
    next: u64,
    /// The pages that have been believed, a bit each.
    believed: Vec<AtomicU64>,
    poisoned: AtomicBool,
    /// How many pages have been copied out of the file: a read that found the page kept in memory is not one.
    read: AtomicU64,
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
        let believed = (0..room.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        Store {
            file,
            header,
            room,
            next,
            believed,
            poisoned: AtomicBool::new(false),
            read: AtomicU64::new(0),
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
        self.next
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
        match number.checked_add(pages) {
            Some(end) if number >= 1 && end <= self.next => Ok(number * self.page_size() as u64),
            _ => Err(Error::NoSuchPage(page)),
        }
    }

    fn bit(&self, number: u64) -> Option<(&AtomicU64, u64)> {
        self.believed.get((number / 64) as usize).map(|bits| (bits, 1 << (number % 64)))
    }

    fn is_believed(&self, number: u64) -> bool {
        self.bit(number).is_some_and(|(bits, bit)| bits.load(Ordering::Relaxed) & bit != 0)
    }

    fn believe(&self, number: u64, believed: bool) {
        if let Some((bits, bit)) = self.bit(number) {
            if believed {
                bits.fetch_or(bit, Ordering::Relaxed)
            } else {
                bits.fetch_and(!bit, Ordering::Relaxed)
            };
        }
    }

    /// Believe no page: each is held to its checksum again the next time it is read from the file. It is for a
    /// check, which has no other way to a store that has read nothing until a database can be opened again.
    pub fn forget(&self) {
        self.believed.iter().for_each(|bits| bits.store(0, Ordering::Relaxed));
    }

    fn poison<T>(&self, error: Error) -> Result<T, Error> {
        self.poisoned.store(true, Ordering::Relaxed);
        Err(error)
    }

    /// Whether `bytes` is the child a parent says: it carries that checksum and that stamp.
    fn is_the_child(bytes: &[u8], (checksum, stamp): Expected) -> Result<bool, Malformed> {
        let header = page::Header::read(bytes)?;
        let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(carried == checksum && header.stamp == stamp)
    }

    /// The bytes of a page, held to what its parent says of it if `expected` is given. `kept` is the reader's
    /// own: the page is taken from it if it is there and is the child, and put into it if it was read.
    ///
    /// # Errors
    ///
    /// [`Error::NoSuchPage`]; [`Error::System`], with nothing changed; and, poisoning the store,
    /// [`Error::Damaged`] for a page from the file that is not whole and [`Error::NotTheChild`] for one from the
    /// file that is whole and is not what `expected` says.
    pub fn page(&self, kept: &mut Kept, page: PageNumber, expected: Option<Expected>) -> Result<Rc<[u8]>, Error> {
        self.live()?;
        let at = self.within(page, 1)?;
        let number = page.get();
        if let Some(bytes) = kept.pages.get(&number) {
            if expected.is_none_or(|expected| Store::<F>::is_the_child(bytes, expected) == Ok(true)) {
                return Ok(Rc::clone(bytes));
            }
            // An earlier page of this number: the number has been used again since it was kept. What is kept of
            // it is replaced by what is read now, and the page is held to its checksum again.
            self.asks()?;
            self.believe(number, false);
        }
        self.asks()?;
        let mut bytes = vec![0; self.page_size()];
        self.file.copy_out(at, &mut bytes)?;
        self.read.fetch_add(1, Ordering::Relaxed);
        let bytes: Rc<[u8]> = bytes.into();
        if !self.is_believed(number) {
            if let Err(why) = page::check_by(&bytes, |before, input| self.file.crc32c(before, input)) {
                return self.poison(Error::Damaged { page, why });
            }
            self.believe(number, true);
        }
        if let Some(expected) = expected {
            match Store::<F>::is_the_child(&bytes, expected) {
                Ok(true) => {}
                Ok(false) => return self.poison(Error::NotTheChild { page }),
                Err(why) => return self.poison(Error::Damaged { page, why }),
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

    /// Give out `pages` pages one after another, and say which is the first. Nothing is written.
    ///
    /// # Errors
    ///
    /// [`Error::System`] if the file had to grow and the system refused: nothing is then given out.
    pub fn take(&mut self, pages: u64) -> Result<PageNumber, Error> {
        self.acts();
        self.live()?;
        let end = self.next + pages;
        let first = PageNumber::new(self.next).filter(|_| end <= 1 << 48).ok_or(Error::System(Fault::Full))?;
        self.room_for(end)?;
        self.next = end;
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
        let mut room = self.room.max(self.file.len() / self.page_size() as u64);
        if end > room {
            room = end.div_ceil(GROWS_BY) * GROWS_BY;
            self.file.grow(room * self.page_size() as u64)?;
        }
        self.room = room;
        if self.believed.len() < room.div_ceil(64) as usize {
            self.believed.resize_with(room.div_ceil(64) as usize, || AtomicU64::new(0));
        }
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
        self.next = end;
        // A bit for each page given out that the file holds: what is past it is read by nothing yet.
        if self.believed.len() < end.div_ceil(64) as usize {
            let held = end.min(self.file.len() / self.page_size() as u64);
            if self.believed.len() < held.div_ceil(64) as usize {
                self.believed.resize_with(held.div_ceil(64) as usize, || AtomicU64::new(0));
            }
        }
        Ok(())
    }

    /// Take how long the file is now for how much room it has: under the writer lock, where another process that had it
    /// may have cut the file short since this one last knew.
    pub fn measure(&mut self) {
        self.acts();
        self.room = self.file.len() / self.page_size() as u64;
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
        self.file.cut(end * self.page_size() as u64)?;
        self.room = end;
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
        self.file.write(at, bytes)?;
        // What is read back is held to its checksum again: it is the file that is believed, not what was meant.
        self.believe(page.get(), false);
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
        (first.get()..first.get() + pages).for_each(|page| self.believe(page, false));
        self.file.write(at, bytes)?;
        Ok(())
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
        let at = self.within(first, (bytes.len() as u64).div_ceil(page as u64))?;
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
