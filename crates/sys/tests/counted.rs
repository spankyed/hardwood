//! What a commit asks of the real system, counted: a system that hands every call to a [`Directory`] and counts the
//! writes, the bytes, the syncs, the grows, the cuts and the holes punched, and how many times a file was asked its
//! length ([`Handle::asked`]). The figures were written before the run that first read them.

#![cfg(any(unix, windows))]

use std::alloc::{GlobalAlloc, Layout, System as Heap};
use std::cell::Cell;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use hardwood_kernel::commit::{Hold, Unlocked};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sys::{Directory, Handle};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u32 = 2_000;

/// What a grow of the data file adds to a commit's asks of a length: none, the grow being handed the length the store
/// knows (W9, W11). A build with checks asks once, to hold what it was handed equal to the length.
const GROW_ASKS: u64 = if cfg!(debug_assertions) { 1 } else { 0 };

/// What a commit asks of a length where it grows nothing, by a process that took the writer lock last: none, the data
/// file as long as it knows (W11). A build with checks asks the data file as the write opens, to hold to it the length
/// it knows, and the journal's segment, to hold to it the length the journal keeps (W10).
const COMMIT_ASKS: u64 = if cfg!(debug_assertions) { 2 } else { 0 };

/// What a commit asks more where another process has taken the writer lock since this one let it go: the data file's
/// length, measured as its write opens (W11). A build with checks asks it there anyway.
const MOVED_ASKS: u64 = if cfg!(debug_assertions) { 0 } else { 1 };

/// The allocator, counting what this thread asks of it: each test is a thread of its own.
struct Asked;

thread_local! {
    static ASKS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

// SAFETY: every call is the system allocator's, with what it was given; the count is a thread's own cell, which
// asks the allocator nothing.
unsafe impl GlobalAlloc for Asked {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ASKS.try_with(|asks| asks.set((asks.get().0 + 1, asks.get().1 + layout.size() as u64)));
        // SAFETY: the caller's layout, as it gave it.
        unsafe { Heap.alloc(layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: what `alloc` gave for this layout.
        unsafe { Heap.dealloc(at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let _ = ASKS.try_with(|asks| asks.set((asks.get().0 + 1, asks.get().1 + size as u64)));
        // SAFETY: what `alloc` gave for this layout, and the caller's new size.
        unsafe { Heap.realloc(at, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Asked = Asked;

/// How many times this thread has asked the allocator, and for how many bytes.
fn asks() -> (u64, u64) {
    ASKS.with(Cell::get)
}

/// What has been asked of the system, by every file of one [`Counted`].
#[derive(Debug, Default)]
struct Counts {
    asked: AtomicU64,
    copying: AtomicU64,
    copies: AtomicU64,
    copied: AtomicU64,
    of_data: AtomicU64,
    sums: AtomicU64,
    summed: AtomicU64,
    writes: AtomicU64,
    bytes: AtomicU64,
    to_data: AtomicU64,
    syncs: AtomicU64,
    grows: AtomicU64,
    cuts: AtomicU64,
    punches: AtomicU64,
}

/// The counts as they stand: asks of the length, those of them a copy made, copies out of a file, their bytes and
/// how many were of the data file, writes, bytes written, syncs, grows, cuts, holes punched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Read {
    asked: u64,
    /// Of the asks, those a copy out of a file made.
    copying: u64,
    copies: u64,
    copied: u64,
    of_data: u64,
    /// Checksums taken, and the bytes they were taken of.
    sums: u64,
    summed: u64,
    writes: u64,
    bytes: u64,
    /// Of the bytes written, those to the data file: the rest are the journal's.
    to_data: u64,
    syncs: u64,
    grows: u64,
    cuts: u64,
    punches: u64,
}

impl Counts {
    fn read(&self) -> Read {
        Read {
            asked: self.asked.load(Relaxed),
            copying: self.copying.load(Relaxed),
            copies: self.copies.load(Relaxed),
            copied: self.copied.load(Relaxed),
            of_data: self.of_data.load(Relaxed),
            writes: self.writes.load(Relaxed),
            sums: self.sums.load(Relaxed),
            summed: self.summed.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            to_data: self.to_data.load(Relaxed),
            syncs: self.syncs.load(Relaxed),
            grows: self.grows.load(Relaxed),
            cuts: self.cuts.load(Relaxed),
            punches: self.punches.load(Relaxed),
        }
    }
}

impl Read {
    fn since(self, before: Read) -> Read {
        Read {
            asked: self.asked - before.asked,
            copying: self.copying - before.copying,
            copies: self.copies - before.copies,
            copied: self.copied - before.copied,
            of_data: self.of_data - before.of_data,
            writes: self.writes - before.writes,
            sums: self.sums - before.sums,
            summed: self.summed - before.summed,
            bytes: self.bytes - before.bytes,
            to_data: self.to_data - before.to_data,
            syncs: self.syncs - before.syncs,
            grows: self.grows - before.grows,
            cuts: self.cuts - before.cuts,
            punches: self.punches - before.punches,
        }
    }
}

/// A file of a [`Counted`]: every call is its handle's, and what the handle asked the system in it is added up.
#[derive(Debug)]
struct Tallied {
    handle: Handle,
    /// Whether it is the data file, and not a segment of the journal.
    data: bool,
    counts: Arc<Counts>,
}

impl Tallied {
    /// Do `call` on the handle, and add the asks of the length it made.
    fn asking<T>(&self, call: impl FnOnce(&Handle) -> T) -> T {
        let before = self.handle.asked();
        let answer = call(&self.handle);
        self.counts.asked.fetch_add(self.handle.asked() - before, Relaxed);
        answer
    }

    /// Do `call`, which reads the file, and add the asks it made to those of a copy as well.
    fn copying<T>(&self, call: impl FnOnce(&Handle) -> T) -> T {
        let before = self.handle.asked();
        let answer = self.asking(call);
        self.counts.copying.fetch_add(self.handle.asked() - before, Relaxed);
        answer
    }

    fn asking_mut<T>(&mut self, call: impl FnOnce(&mut Handle) -> T) -> T {
        let before = self.handle.asked();
        let answer = call(&mut self.handle);
        self.counts.asked.fetch_add(self.handle.asked() - before, Relaxed);
        answer
    }
}

impl File for Tallied {
    fn len(&self) -> u64 {
        self.asking(File::len)
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.counts.copies.fetch_add(1, Relaxed);
        self.counts.copied.fetch_add(into.len() as u64, Relaxed);
        self.counts.of_data.fetch_add(u64::from(self.data), Relaxed);
        self.copying(|handle| handle.copy_out(at, into))
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.counts.copies.fetch_add(1, Relaxed);
        self.copying(|handle| handle.compare(at, len, with))
    }

    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        self.counts.sums.fetch_add(1, Relaxed);
        self.counts.summed.fetch_add(input.len() as u64, Relaxed);
        self.handle.crc32c(before, input)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.counts.writes.fetch_add(1, Relaxed);
        self.counts.bytes.fetch_add(bytes.len() as u64, Relaxed);
        if self.data {
            self.counts.to_data.fetch_add(bytes.len() as u64, Relaxed);
        }
        self.asking_mut(|handle| handle.write(at, bytes))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.counts.grows.fetch_add(1, Relaxed);
        self.asking_mut(|handle| handle.grow(len))
    }

    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        self.counts.grows.fetch_add(1, Relaxed);
        self.asking_mut(|handle| handle.grow_from(was, len))
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        self.counts.punches.fetch_add(1, Relaxed);
        self.asking_mut(|handle| handle.punch(at, len))
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        self.counts.cuts.fetch_add(1, Relaxed);
        self.asking_mut(|handle| handle.cut(len))
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.counts.syncs.fetch_add(1, Relaxed);
        self.asking_mut(File::sync)
    }

    fn syncs(&self) -> bool {
        self.handle.syncs()
    }
}

/// A directory whose files count what is asked of them.
#[derive(Debug)]
struct Counted {
    directory: Directory,
    counts: Arc<Counts>,
}

impl Counted {
    fn tallied(&self, handle: Handle, data: bool) -> Tallied {
        Tallied { handle, data, counts: Arc::clone(&self.counts) }
    }
}

impl System for Counted {
    type File = Tallied;
    type Shared = <Directory as System>::Shared;

    fn data(&mut self) -> Result<Tallied, Fault> {
        self.directory.data().map(|handle| self.tallied(handle, true))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.directory.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Tallied>, Fault> {
        Ok(self.directory.segment(number, make)?.map(|handle| self.tallied(handle, false)))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.directory.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.directory.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.directory.shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.directory.slots(of, block, words)
    }

    fn me(&self) -> u64 {
        self.directory.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.directory.others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.directory.forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.directory.lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.directory.unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.directory.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.directory.wake(word)
    }

    fn now(&self) -> u64 {
        self.directory.now()
    }
}

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-sys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// How many segments the journal in `dir` has.
fn segments(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .expect("it is there")
        .filter(|entry| entry.as_ref().is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("journal-")))
        .count()
}

/// A commit that seals its segment asks one length more, the old segment's for room where its record does not fit by
/// what was known of it, and makes the next, which is a grow; the commit after it asks as any other, since what was
/// made is kept (W10). Counted from the first commit of a database made, over several seals. Written before the
/// run: in a release build one ask a commit, two more where it seals; in one with checks two, and three more.
///
/// Written before W11's run: a seal asks the old segment once more than a commit, as before, the grows asking
/// nothing more in a release build. Read: one more again, in both builds. The making of the next segment asks its
/// length to hand its grow (`Journal::make`), since another's failed seal may have made it already; that ask was
/// among [`GROW_ASKS`] while a grow of the data file asked one too, and stands apart now that it asks none. So a
/// seal asks two more than a commit.
#[test]
fn a_commit_that_seals_asks_the_old_segment_once_and_the_one_after_it_asks_as_any() {
    let dir = fresh("counted-seals");
    let counts = Arc::new(Counts::default());
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let system = Counted { directory, counts: Arc::clone(&counts) };
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut each = Vec::new();
    for round in 0..40u32 {
        let (before, had) = (counts.read(), segments(&dir));
        hold.transact(|db| db.put(b"t", &key(round), &[round as u8; 100_000]).map(|_| ())).expect("it is committed");
        each.push((segments(&dir) - had, counts.read().since(before)));
    }
    let sealed = each.iter().filter(|(sealed, _)| *sealed > 0).count();
    assert!(sealed >= 3, "{sealed} seals: {each:#?}");
    for (round, (sealed, commit)) in each.iter().enumerate() {
        assert!(*sealed <= 1, "commit {round}: {each:#?}");
        assert_eq!(
            commit.asked - commit.copying,
            COMMIT_ASKS + 2 * *sealed as u64 + GROW_ASKS * commit.grows,
            "commit {round}: {each:#?}"
        );
    }
    assert!(
        each.windows(2).any(|pair| pair[0].0 == 1 && pair[1].0 == 0 && pair[1].1.grows == 0),
        "no commit after a seal was counted alone: {each:#?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn key(n: u32) -> Vec<u8> {
    format!("key-{n:08}").into_bytes()
}

/// A commit asked two files their length, whatever it writes (#380): the data file once as its write opens
/// (`Store::measure`), and the journal once as its record is appended. No write of it asks, each being within what
/// its open knows. Where it grows the data file it asked twice more, once by the store that finds no room and once
/// by the file that grows; since W9 the grow is handed what the store asked, and it asks once more ([`GROW_ASKS`]).
/// Written before W9's run: two asks a commit, three where it grows, in a release build; and as before in a build
/// with checks, whose grow asks again to hold what it was handed. Since W10 the journal keeps what it knows of a
/// segment's length and asks only where a record does not fit by it ([`COMMIT_ASKS`]). Written before W10's run:
/// one ask a commit and two where it grows, in a release build, and in a build with checks two and four, its
/// journal asking every time to hold the length it keeps. Since W11 the data file is not measured where the count of
/// takes of the writer lock is as this process's last take left it, and a grow is handed the length the store knows
/// ([`MOVED_ASKS`]). Written before W11's run: no ask a commit and none more where it grows, in a release build, and
/// one where another took the lock between; in a build with checks two and three, as many where another took it.
/// None here cuts a file or punches a hole.
///
/// A copy out of a file asks where no map covers what it reads. A commit's few reads are covered on Linux and
/// macOS and ask nothing; on Windows they are not, and each asks once: 5 asks a commit where 2 are read elsewhere
/// (run 48786777224). So the asks a copy made are counted apart: none where the map covers, and no more than one a
/// copy anywhere. Since W12 a copy within what its open knows asks nothing, map or none: written before W12's run,
/// no ask of a copy on Windows either, in a release build; one a copy there in a build with checks, which asks first.
///
/// Written before the run, for a commit that changes one row of a tree of 2,000: no ask; no grow, cut or punch; one
/// write to the journal; and the data file's changed pages, the row's leaf, its tree's root, the catalog's leaf and
/// one page of the space kept, in four writes or fewer of 16 KiB together; no sync, in a directory opened without
/// one. Read: two asks, the two above, which the figure had left out; two or three writes of 16,574 bytes, four
/// pages and a record of 190; the rest as written.
///
/// And a commit that changes every fifth row asks the same two. Written before the run: ten writes or more. Read:
/// three or four, of 288,032 bytes: 70 pages that lie one after another go out in one.
#[test]
fn a_commit_asks_the_data_file_and_the_journal_their_length_once_each_whatever_it_writes() {
    let dir = fresh("counted");
    let counts = Arc::new(Counts::default());
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let system = Counted { directory, counts: Arc::clone(&counts) };
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &key(n), &[7; 100]).map(|_| ()))).expect("it loads");
    let mut each = Vec::new();
    for round in 0..6u8 {
        let before = counts.read();
        hold.transact(|db| db.put(b"t", &key(1_000), &[round; 100]).map(|_| ())).expect("it is committed");
        each.push(counts.read().since(before));
    }
    assert_eq!(hold.tree().get(At::Newest, b"t", &key(1_000)), Ok(Some(vec![5; 100])));
    for (round, commit) in each.iter().enumerate() {
        assert_eq!((commit.cuts, commit.punches), (0, 0), "commit {round}: {each:#?}");
        assert_eq!(commit.asked - commit.copying, COMMIT_ASKS + GROW_ASKS * commit.grows, "commit {round}: {each:#?}");
        assert!(commit.copying <= commit.copies, "commit {round}: {each:#?}");
        // Covered by a map, or within what the open knows (W12); a build with checks asks first where none covers.
        #[cfg(any(not(windows), not(debug_assertions)))]
        assert_eq!(commit.copying, 0, "commit {round}: {each:#?}");
        assert_eq!(commit.syncs, 0, "commit {round}: {each:#?}");
        assert!((2..=3).contains(&commit.writes), "commit {round}: {each:#?}");
        assert_eq!(commit.bytes, 4 * u64::from(PAGE) + 190, "commit {round}: {each:#?}");
    }
    let mut wide = Vec::new();
    for round in 0..3u8 {
        let before = counts.read();
        hold.transact(|db| (0..ROWS).step_by(5).try_for_each(|n| db.put(b"t", &key(n), &[round; 100]).map(|_| ())))
            .expect("it is committed");
        wide.push(counts.read().since(before));
    }
    for (round, commit) in wide.iter().enumerate() {
        assert!(commit.bytes >= 50 * u64::from(PAGE), "a wide commit {round} wrote little: {wide:#?}");
        assert!(commit.writes <= 4, "a wide commit {round}: {wide:#?}");
        assert_eq!((commit.cuts, commit.punches), (0, 0), "a wide commit {round}: {wide:#?}");
        assert_eq!(
            commit.asked - commit.copying,
            COMMIT_ASKS + GROW_ASKS * commit.grows,
            "a wide commit {round}: {wide:#?}"
        );
        assert!(commit.copying <= commit.copies, "a wide commit {round}: {wide:#?}");
        // Covered by a map, or within what the open knows (W12); a build with checks asks first where none covers.
        #[cfg(any(not(windows), not(debug_assertions)))]
        assert_eq!(commit.copying, 0, "a wide commit {round}: {wide:#?}");
    }
    let grown: u64 = each.iter().chain(&wide).map(|commit| commit.grows).sum();
    assert!(grown > 0, "no commit grew the file: the asks of a grow were not met");
    // Opened again, a process knows nothing of the segment it appends to: its first commit asks its length, and keeps
    // what it was answered (W10), so every commit after asks as one that made its segment. The first does more than
    // that, what an open leaves to its first write, and is not counted here.
    drop(hold);
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let mut hold =
        Hold::open(Counted { directory, counts: Arc::clone(&counts) }, WHICH, LEAST).expect("it is opened again");
    let mut opened = Vec::new();
    for round in 0..3u8 {
        let before = counts.read();
        hold.transact(|db| db.put(b"t", &key(1_001), &[round; 100]).map(|_| ())).expect("it is committed");
        opened.push(counts.read().since(before));
    }
    for (round, commit) in opened.iter().enumerate().skip(1) {
        assert_eq!(
            commit.asked - commit.copying,
            COMMIT_ASKS + GROW_ASKS * commit.grows,
            "commit {round} opened again: {opened:#?}"
        );
    }
    // Another takes the writer lock between two of its commits: the first after asks the data file once more, the
    // count of takes moved (W11), and the next asks as before. Each of the other's commits is counted with them, and
    // only this hold's are held here.
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let mut other =
        Hold::open(Counted { directory, counts: Arc::clone(&counts) }, WHICH, LEAST).expect("another joins");
    let mut moved = Vec::new();
    for round in 0..3u8 {
        other.transact(|db| db.put(b"t", &key(1_002), &[round; 100]).map(|_| ())).expect("the other commits");
        let before = counts.read();
        hold.transact(|db| db.put(b"t", &key(1_001), &[round; 100]).map(|_| ())).expect("it is committed");
        let after = counts.read().since(before);
        let before = counts.read();
        hold.transact(|db| db.put(b"t", &key(1_001), &[round; 100]).map(|_| ())).expect("it is committed");
        moved.push((after, counts.read().since(before)));
    }
    for (round, (after, again)) in moved.iter().enumerate() {
        assert_eq!(
            after.asked - after.copying,
            COMMIT_ASKS + MOVED_ASKS + GROW_ASKS * after.grows,
            "the commit after another's, {round}: {moved:#?}"
        );
        assert_eq!(
            again.asked - again.copying,
            COMMIT_ASKS + GROW_ASKS * again.grows,
            "the commit after that, {round}: {moved:#?}"
        );
    }
    drop(other);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a read through an open that writes nothing asks of the system once its pages are kept: the check of the
/// journal's checkpoints that ends it, and nothing of the data file. One get of a tree of 2,000 rows loaded in one
/// commit and synced, then `small` commits of one row, each synced before the next, and the writer closed.
///
/// Written before the run: three copies out of the journal, of under 300 bytes together, design.md's "one record
/// and eight bytes"; and an ask of a length for each copy, since a file read with no map asks before every copy
/// (`Handle::copy_out`).
///
/// Read: as written wherever a commit follows the load, three copies of 198 bytes, the last record and eight; and
/// with none after it, where no record vouches for a place, the whole journal, 252,257 bytes in eight copies.
///
/// Since D2c, every sync here leaves a record that vouches for what it made durable, 40 bytes, its header alone, and
/// that is the newest record a read finds. Written before the run: the vouch and eight bytes, 48, in two copies, at
/// every count of small commits, and at none the whole journal no longer, the load's sync vouching; with the check,
/// that and the whole journal with one copy and 40 bytes more for each vouch in it. Read: 48 bytes at every count, as
/// written, but in three copies, since a record is read as its length and then whole (`Reading::whole`), and four
/// bytes more say nothing follows: #389's 198 were 4, 190 and 4 the same way. And so with the check each vouch is two
/// copies and 44 bytes more, not one and 40.
///
/// Each copy asked the segment's length, three a read, until W12: a copy within what the open knows of the length asks
/// nothing, a segment being made whole before anything is written into it. Written before W12's run: no ask a read,
/// the copies and bytes as they were; and with the check one a copy, as before.
///
/// A build with checks reads more, and that is not what a read costs: there `Unlocked::check` reads the whole
/// journal again at every read, to hold what it read on to it. Counted at the system, as here, that reading is
/// among the copies, so the figures are held by build. (It was first read in such a build alone and taken for a
/// defect, 252 KiB a read; the kernel's writer said what it was.)
#[test]
fn a_read_that_writes_nothing_ends_by_reading_the_journal_and_asks_nothing_of_its_length() {
    /// Copies and bytes a read, by how many small commits follow the load.
    const READ: [(u64, u64); 4] = [(3, 48), (3, 48), (3, 48), (3, 48)];
    /// The same in a build with checks, the whole journal read again among them.
    const WITH_THE_CHECK: [(u64, u64); 4] = [(13, 252_349), (17, 252_587), (21, 252_825), (25, 253_063)];
    let figures = if cfg!(debug_assertions) { WITH_THE_CHECK } else { READ };
    for (small, today) in figures.into_iter().enumerate() {
        let dir = fresh("counted-reading");
        {
            let directory = Directory::open(&dir).expect("it opens");
            let mut hold = Hold::make(directory, PAGE, WHICH, LEAST, 1).expect("it is made");
            hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &key(n), &[7; 100]).map(|_| ())))
                .expect("it loads");
            hold.sync().expect("it syncs");
            for _ in 0..small {
                hold.transact(|db| db.put(b"t", &key(1_000), &[7; 100]).map(|_| ())).expect("it is committed");
                hold.sync().expect("it syncs");
            }
        }
        let counts = Arc::new(Counts::default());
        let directory = Directory::open_reading(&dir).expect("it opens");
        let system = Counted { directory, counts: Arc::clone(&counts) };
        let mut unlocked = Unlocked::open(system, WHICH, LEAST).expect("it opens");
        let mut each = Vec::new();
        for _ in 0..5 {
            let before = counts.read();
            let got = unlocked.read(|db| db.get(At::Writing, b"t", &key(1_000))).expect("it is read");
            assert_eq!(got, Some(vec![7; 100]));
            each.push(counts.read().since(before));
        }
        for (round, read) in each.iter().enumerate().skip(1) {
            assert_eq!(read.of_data, 0, "{small} small commits, read {round}: {each:#?}");
            // A copy within what the open knows asks nothing (W12); with the check, each asks first, the definition.
            let asks = if cfg!(debug_assertions) { read.copies } else { 0 };
            assert_eq!(read.asked, asks, "{small} small commits, read {round}: {each:#?}");
            assert_eq!((read.copies, read.copied), today, "{small} small commits, read {round}: {each:#?}");
            assert_eq!((read.writes, read.syncs, read.grows, read.cuts, read.punches), (0, 0, 0, 0, 0));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What a commit that puts a large value whole writes, against the value's length: a reply's text of 18,800 bytes,
/// put again at every flush, over a tree of 2,000 rows.
///
/// Written before the run: the journal's record carries the value whole, 18,800 bytes and some 200 of its own; and
/// the data file takes the value's five pages and four of the tree and the space kept, nine pages, 36,864 bytes.
/// So the text goes out twice a put, some 55,900 bytes for 18,800.
///
/// Read: as written. 36,864 bytes to the data file and 18,890 to the journal, the value and 90 bytes: 55,754 for
/// 18,800, in two to four writes. LMDB writes the value once, in pages of 16 KiB.
///
/// And the work of a put, for the kernel's writer, who asked for the split before a piece. Written before the run:
/// two pages turned into rows, the branch the write changes under and the catalog's leaf; no page copied out of the
/// file; 60 asks of the allocator or fewer. Read, in a release build: one page turned into rows; three pages copied
/// out of the file, 12,288 bytes, every put; and some 500 asks of the allocator for some 350,000 bytes, nineteen
/// times the value. By size, in one put: 8 asks of 16 to 32 KiB, 145,568 bytes, the value copied seven or eight
/// times, and one of 32 KiB; 19 of a page's size, 81,744 bytes, two for each page written; 124 of 128 to 255 bytes,
/// 66 of 64 to 127 and 214 of under 16. The allocator's figures move by a few a put, so they are held to a range;
/// a build with checks asks twice as often, some 1,030 times for 570,000 bytes, and is held to its own.
#[test]
fn a_large_value_put_whole_is_written_to_the_journal_and_to_the_data_file() {
    const TEXT: usize = 18_800;
    let dir = fresh("counted-whole");
    let counts = Arc::new(Counts::default());
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let system = Counted { directory, counts: Arc::clone(&counts) };
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &key(n), &[7; 100]).map(|_| ()))).expect("it loads");
    let mut each = Vec::new();
    let mut work = Vec::new();
    for round in 0..6u8 {
        let text = vec![round; TEXT];
        let before = counts.read();
        let tree = hold.tree();
        let was = (tree.pages_as_rows(), tree.store().pages_read(), tree.store().structures_held(), asks());
        hold.transact(|db| db.put(b"t", &key(1_000), &text).map(|_| ())).expect("it is committed");
        let tree = hold.tree();
        let (allocations, allocated) = (asks().0 - was.3.0, asks().1 - was.3.1);
        work.push((
            tree.pages_as_rows() - was.0,
            tree.store().pages_read() - was.1,
            tree.store().structures_held() - was.2,
            allocations,
            allocated,
        ));
        each.push(counts.read().since(before));
    }
    // The work of a put, held as it is today: what the pieces that follow bring down.
    for (round, (as_rows, copied, held, allocations, allocated)) in work.iter().copied().enumerate() {
        // No page is held to its structure: what the put reads, the store laid (W26). One was.
        assert_eq!((as_rows, copied, held), (1, 3, 0), "put {round}: {work:?}");
        // A build with checks asks about twice as often, for its checks.
        let (asks, bytes) =
            if cfg!(debug_assertions) { (590..=690, 460_000..=520_000) } else { (125..=175, 240_000..=290_000) };
        assert!(asks.contains(&allocations), "put {round}: {work:?}");
        assert!(bytes.contains(&allocated), "put {round}: {work:?}");
    }
    for (round, commit) in each.iter().enumerate() {
        assert_eq!(commit.to_data, 9 * u64::from(PAGE), "commit {round}: {each:#?}");
        assert_eq!(commit.bytes - commit.to_data, TEXT as u64 + 90, "commit {round}: {each:#?}");
        assert!((2..=4).contains(&commit.writes), "commit {round}: {each:#?}");
        assert_eq!(commit.syncs, 0, "commit {round}: {each:#?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every leaf of a tree written by one commit, a row in ten put over itself the same size: what a leaf written asks
/// of the allocator, many times over, so that one ask more a leaf is outside what the figure moves by (W20). The
/// tree is 27 leaves under a root, and a leaf written goes to its parent under the separator the node read has, no
/// copy of it: with the copy, counting and writing, the commit asks 54 times more, where commit to commit it moves
/// by ten. Read: 3,674 to 3,684 in release, eighteen a row put, which is what the pieces that follow bring down;
/// and 3,624 to 3,633 with W24, the root's separators read into one buffer.
#[test]
fn a_commit_that_writes_every_leaf_asks_the_allocator_for_no_copy_of_a_leaf_s_separator() {
    let dir = fresh("counted-every-leaf");
    let counts = Arc::new(Counts::default());
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let system = Counted { directory, counts: Arc::clone(&counts) };
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &key(n), &[7; 100]).map(|_| ()))).expect("it loads");
    let mut each = Vec::new();
    for round in 0..8u8 {
        let was = asks();
        hold.transact(|db| (0..ROWS).step_by(10).try_for_each(|n| db.put(b"t", &key(n), &[round; 100]).map(|_| ())))
            .expect("it is committed");
        each.push(asks().0 - was.0);
    }
    // A build with checks asks seven times as often, for its checks, the pass over each page laid among them (W26).
    let often = if cfg!(debug_assertions) { 25_730..=25_800 } else { 3_605..=3_650 };
    assert!(each.iter().all(|asks| often.contains(asks)), "{each:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn row_key(kind: &str, number: u64) -> Vec<u8> {
    [b"row/", kind.as_bytes(), b"/", &number.to_be_bytes()[..]].concat()
}

fn edge_keys(from: u64, to: u64) -> [Vec<u8>; 2] {
    let key = |side: &[u8], at: u64, other: u64| {
        [side, b"has_message_text/", &at.to_be_bytes()[..], b"/", &other.to_be_bytes()[..]].concat()
    };
    [key(b"edge/out/", from, to), key(b"edge/in/", to, from)]
}

/// A flush of a reply as the app writes one today (`Trace::streamed_reply_as_the_app_writes_it` of the measuring
/// program, by hand): the message read, a segment of what arrived put, and the two keys of its link; and at the
/// thirty-second segment the text so far put whole, the message put, and every segment and its link deleted. Over
/// 20,000 rows, as many links and 200 texts.
///
/// Written before the run, for a flush that does not fold: 8 to 10 pages to the data file, a leaf and its branches
/// in each of two trees, the catalog and the space kept; about 400 bytes to the journal. Read: 10 pages, as
/// written, and 300 bytes where about 400 were. What was not written and is the finding: to write those 40,960 bytes a flush asks the
/// allocator about 1,500 times for about 500,000 bytes, twelve times what it writes. It turns 5 pages into rows
/// and copies 9 out of the file. A flush that folds writes 15 or 16 pages and its text and 5,003 bytes to the
/// journal, and asks about 4,000 times for about a million bytes.
///
/// With W14, a branch gathering its children once, a flush that does not fold asks about 1,170 times for about
/// 360,000 bytes, nine times what it writes, and one that folds about 3,520 times for about 820,000. What holds the
/// asks is what the pieces that follow bring down (`docs/track.md`, W14), as the put's are held above.
///
/// With W17, a laid leaf written making no rows, about 815; and with W20, a fence borrowed from the node it came from
/// and pushed into its parent's vector, 450 to 473 where under 400 was written. What is left of that size is the
/// load's: a branch read into a node copies every separator out of its page, about 216 a flush here.
///
/// With W24, a branch's separators read into one buffer its entries share, 290 to 313 where under 290 was written:
/// 160 fewer, not 216, some of that size being other than separators. The bytes asked for rise by about 30,000 a
/// flush, the buffer being sized to what the keys can be and not to what they are.
///
/// With W21's first part, a run of pages gathered into a buffer asked for once at the run's length, 313,192 to
/// 351,280 bytes where 342,064 to 396,336 were asked: under 330,000 was written, a run taken for all ten pages of a
/// flush, and a flush's pages lie in several runs.
///
/// With W25, the pages a write still has pushed and sorted once where each was inserted into a set, 268 to 290
/// asks where 288 to 310 were asked: under 297 was written.
#[test]
fn a_reply_flush_as_the_app_writes_it_asks_for_twelve_times_what_it_writes() {
    const MESSAGE: u64 = 10_000;
    const FOLD: usize = 32;
    let dir = fresh("counted-reply");
    let counts = Arc::new(Counts::default());
    let directory = Directory::open(&dir).expect("it is there").without_sync();
    let system = Counted { directory, counts: Arc::clone(&counts) };
    let mut hold = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    for thousand in 0..20u64 {
        hold.transact(|db| {
            (thousand * 1_000..(thousand + 1) * 1_000).try_for_each(|n| {
                db.put(b"rows", &row_key("message", n), &[7; 185])?;
                let [out, back] = edge_keys(n, n + 1);
                db.put(b"edges", &out, &[])?;
                db.put(b"edges", &back, &[])?;
                if n % 100 == 0 {
                    db.put(b"large", &[b"large/message/text/", &n.to_be_bytes()[..]].concat(), &[9; 18_800])?;
                }
                Ok(())
            })
        })
        .expect("it loads");
    }
    let (row, field) = (row_key("message", MESSAGE), [b"large/message/text/", &MESSAGE.to_be_bytes()[..]].concat());
    let mut text: Vec<u8> = Vec::new();
    let mut segments: Vec<u64> = Vec::new();
    let mut each = Vec::new();
    for flush in 0..(2 * FOLD as u64) {
        let more = vec![flush as u8; 78];
        text.extend_from_slice(&more);
        let segment = 1_000_000 + flush;
        segments.push(segment);
        let folds = segments.len() >= FOLD;
        let before = counts.read();
        let tree = hold.tree();
        let was = (tree.pages_as_rows(), tree.store().pages_read(), tree.store().structures_held(), asks());
        hold.transact(|db| {
            db.get(At::Writing, b"rows", &row)?;
            db.put(b"rows", &row_key("segment", segment), &more)?;
            let [out, back] = edge_keys(MESSAGE, segment);
            db.put(b"edges", &out, &[])?;
            db.put(b"edges", &back, &[])?;
            if folds {
                db.get(At::Writing, b"large", &field)?;
                db.put(b"large", &field, &text)?;
                db.put(b"rows", &row, &[8; 185])?;
                for segment in &segments {
                    let [out, back] = edge_keys(MESSAGE, *segment);
                    db.delete(b"edges", &out)?;
                    db.delete(b"edges", &back)?;
                    db.delete(b"rows", &row_key("segment", *segment))?;
                }
            }
            Ok(())
        })
        .expect("it is committed");
        if folds {
            segments.clear();
        }
        let tree = hold.tree();
        let work = (
            tree.pages_as_rows() - was.0,
            tree.store().pages_read() - was.1,
            tree.store().structures_held() - was.2,
            asks().0 - was.3.0,
            asks().1 - was.3.1,
        );
        each.push((folds, text.len() as u64, counts.read().since(before), work));
    }
    // The first two flushes, and the two after a fold, make the segments' and the links' places again; every one
    // between is the same.
    let settled = each.iter().copied().enumerate().filter(|(flush, _)| flush % FOLD >= 2);
    for (flush, (folds, text, commit, (as_rows, copied, held, asks, asked))) in settled {
        let (pages, journal) = (commit.to_data / u64::from(PAGE), commit.bytes - commit.to_data);
        assert_eq!(commit.to_data % u64::from(PAGE), 0, "flush {flush}: {each:#?}");
        assert!((4..=9).contains(&commit.writes), "flush {flush}: {each:#?}");
        // A build with checks asks more than twice as often, for its checks.
        let checked = cfg!(debug_assertions);
        let (often, bytes) = match (folds, checked) {
            (false, false) => (250..=296, 290_000..=365_000),
            (false, true) => (1_850..=2_650, 760_000..=890_000),
            (true, false) => (2_150..=2_330, 720_000..=770_000),
            (true, true) => (5_700..=5_950, 1_540_000..=1_610_000),
        };
        if folds {
            assert!((15..=16).contains(&pages), "flush {flush}: {each:#?}");
            assert_eq!(journal, text + 5_003, "flush {flush}: {each:#?}");
            assert_eq!((as_rows, copied, held), (7, 12, 0), "flush {flush}: {each:#?}");
        } else {
            assert_eq!(pages, 10, "flush {flush}: {each:#?}");
            assert_eq!(journal, 300, "flush {flush}: {each:#?}");
            // None held to its structure, the store having laid what the flush reads (W26): two were.
            assert_eq!((as_rows, copied, held), (5, 9, 0), "flush {flush}: {each:#?}");
        }
        assert!(often.contains(&asks), "flush {flush}: {asks} asks: {each:#?}");
        assert!(bytes.contains(&asked), "flush {flush}: {asked} bytes asked: {each:#?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
