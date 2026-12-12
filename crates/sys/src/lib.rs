//! The real system: what the kernel asks of a system (`hardwood_kernel::system`), done with a directory of files on
//! the machine the process runs on.
//!
//! A database is a directory. In it:
//!
//! | file | what it is |
//! | --- | --- |
//! | `data` | the data file |
//! | `journal-<n>` | journal segment `n` |
//! | `lock` | the lock file's memory, mapped shared by every process |
//! | `writer`, `recovery` | the writer lock and the recovery lock, one file each, since a lock is of a whole file |
//! | `own-<n>` | the own lock of the process numbered `n`, and its reader slots |
//!
//! **Locks** are taken as `docs/design.md` (Locks) says and the probes hold: an open-file-description lock on Linux
//! and `flock` on the other Unix systems, each of a whole file, and on Windows a `LockFileEx` lock of one byte far
//! past anything a file holds, since such a lock also refuses reads and writes of what it covers. Each is held by
//! the open and let go by unlocking it. No file is inherited by a process this one starts: the standard library
//! opens every one close-on-exec on Unix and not inheritable on Windows. On Windows every file is opened sharing
//! deletion, without which another process's own file could not be removed while it is open.
//!
//! **The lock file's memory** is the `lock` file mapped shared (a view of a file mapping on Windows), a word an
//! `AtomicU64`: every process that maps the
//! file reaches the same memory, and after the machine restarts it is what the file was last written as, which the
//! kernel never reads before it has laid it out. **Reader slots** are the same in a process's own file: a header word
//! that says how many words a block is, and the blocks after it.
//!
//! **Wake** is a futex on the word's address on Linux, and macOS's wait on an address from 14.4, each shared between
//! processes since the mapping is, and on Windows an event named for the database and the word. On a macOS before
//! 14.4 a wait sleeps a moment and returns, which the contract allows (a wait may return for no reason): the mailbox
//! for it is owed (`docs/plan.md`).
//!
//! **A checksum** is the format's CRC32C by the processor's own instruction where it has one ([`crc32c`]): the same
//! sum on every input, which is all the kernel asks of it.
//!
//! **The clock** is the system's monotonic clock (`GetTickCount64` on Windows), which is one clock for every process
//! on the machine.
//!
//! **A process's number** is drawn at random once its own file is made with that name and no other process has
//! one: an own file is made only if its name is new, so two processes never have one number while both are there,
//! and a number used before is drawn again only by chance of one in 2^64. The file is made as `own-<n>.new`, which
//! nobody lists, and is given its own name, by a link, once its lock is first held: found under it, it is always
//! locked by a live process or left by a gone one, and never there unlocked while its process is starting. The
//! `.new` is locked from when it is made; one another opener can lock is a dead starter's, and it removes it,
//! while holding its lock, so that a starter that locks after finds the name gone and draws again.

#![cfg(any(unix, windows))]

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Scratch, never merged: how many syncs of a file this process made, and the nanoseconds in them.
pub static SYNCS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Scratch, never merged: those of them of a file over 64 MiB, the data file.
pub static BIG_SYNCS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Scratch, never merged.
pub static SYNC_NANOS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_kernel::system::{self, Fault, How, Lock, Shared, System};

/// What the system's error is, as the kernel is told it.
fn fault(error: &io::Error) -> Fault {
    match error.raw_os_error() {
        Some(code) if os::is_full(code) => Fault::Full,
        Some(code) => Fault::Io(code),
        None => Fault::Io(-1),
    }
}

/// A file of the database, as one open of it: the data file read through a map where the system has one
/// (`crates/sys/src/mapped.rs`), and every other file, and every file elsewhere, with `pread`.
#[derive(Debug)]
pub struct Handle {
    file: File,
    map: Option<std::sync::Arc<mapped::Mapped>>,
    /// How long the file was last seen to be, by this handle's own growing and cutting or by asking: a read within it
    /// through the map asks nothing of the system.
    known: AtomicU64,
    /// Whether a sync puts what was written on the medium: not in a directory opened without ([`Directory::without_sync`]).
    syncs: bool,
    /// How many times it has asked the system the file's length: [`Handle::asked`].
    asked: AtomicU64,
}

impl Handle {
    /// Grow a file whose length is `file` to `len`: never shorter, and nothing done where it is that long already.
    fn grow_known(&mut self, file: u64, len: u64) -> Result<(), Fault> {
        if len < file {
            return Err(Fault::Shrinks { len, file });
        }
        if len == file {
            return Ok(());
        }
        self.file.set_len(len).map_err(|error| fault(&error))?;
        self.known.store(len, Ordering::Release);
        Ok(())
    }

    fn of(file: File, map: bool, syncs: bool) -> Handle {
        let map = if map { mapped::Mapped::of(&file) } else { None };
        let known = AtomicU64::new(file.metadata().map_or(0, |metadata| metadata.len()));
        Handle { file, map, known, syncs, asked: AtomicU64::new(0) }
    }

    /// How many times it has asked the system how long the file is since it was opened: a write within what it knows
    /// asks nothing. For tests and readings; not part of the door.
    #[doc(hidden)]
    #[must_use]
    pub fn asked(&self) -> u64 {
        self.asked.load(Ordering::Relaxed)
    }

    /// The bytes at `at` read through the map, if it covers them: answered as `pread` answers, but that a read past
    /// the end the system's last page holds reads zeros there, as a map of it does.
    fn mapped(&self, at: u64, into: &mut [u8]) -> Option<Result<(), Fault>> {
        let map = self.map.as_ref().filter(|map| map.covers(at, into.len()))?;
        let within = at.checked_add(into.len() as u64).is_some_and(|end| end <= self.known.load(Ordering::Acquire));
        if within && map.copy_out(at, into).is_ok() {
            return Some(Ok(()));
        }
        // Past what was last seen, or a fault: the length asked again, and the read answered by it.
        let file = system::File::len(self);
        if let Some(past) = Fault::past_the_end(at, into.len(), file) {
            return Some(Err(past));
        }
        Some(map.copy_out(at, into).map_err(|()| Fault::Io(mapped::FAULTED)))
    }
}

impl system::File for Handle {
    /// Asked of the system, and kept as what this open knows.
    fn len(&self) -> u64 {
        self.asked.fetch_add(1, Ordering::Relaxed);
        let len = self.file.metadata().map_or(0, |metadata| metadata.len());
        self.known.store(len, Ordering::Release);
        len
    }

    /// By the processor's own instruction where it has one ([`crc32c`]).
    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        crc32c::crc32c(before, input)
    }

    /// Read without asking the length (W12): the read answers it. A file as long as the read needs reads whole,
    /// whatever this open knew of it; one shorter, cut by another process or never so long, reads short, and the
    /// length is asked then for the fault. So the answer is what asking first would have given. That holds of a read
    /// of a byte or more that ends where `pread` can reach: a read of nothing reads nothing wherever it is, and one
    /// past `i64::MAX` is refused by the system as no length is, so both ask first. A read across the end faults
    /// with `into` holding what the file had up to it, where asking first would have left it as it was: what `into`
    /// holds after a fault is not said.
    ///
    /// A build with checks asks first, which is the definition, and holds the answer to what that would have given.
    /// Asked first and found within, the definition reads too, and answers what the read answers, short or whole: a
    /// file shorter than its length says, as one of the kernel's on Linux may be, reads short both ways. So the one
    /// answer the two can differ by is a read that comes back whole where asking first said it was past the end. Then
    /// it asks again: a length moved between is another process's grow, and nothing is held; a length that did not
    /// move is a defect. A grow and a cut back to the same length between the two asks is held as one too, which no
    /// answer of the read's is wrong by: a false alarm of the check, let stand.
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        if let Some(read) = self.mapped(at, into) {
            return read;
        }
        let plain = !into.is_empty() && at.checked_add(into.len() as u64).is_some_and(|end| end <= i64::MAX as u64);
        let first = (cfg!(debug_assertions) || !plain).then(|| system::File::len(self));
        if let Some(file) = first
            && !plain
            && let Some(past) = Fault::past_the_end(at, into.len(), file)
        {
            return Err(past);
        }
        let answer = match os::read_at(&self.file, into, at) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Err(Fault::PastTheEnd { at, len: into.len() as u64, file: system::File::len(self) })
            }
            Err(error) => Err(fault(&error)),
        };
        if let Some(file) = first
            && answer.is_ok()
            && Fault::past_the_end(at, into.len(), file).is_some()
        {
            let now = system::File::len(self);
            assert_ne!(
                now,
                file,
                "a copy of {} bytes at {at} read whole, where asking first said past the end of a file of {file} bytes",
                into.len(),
            );
        }
        answer
    }

    /// Within what this open knows of the length, without asking it ([`system::File::write`]); past it, asked again,
    /// since another open may have grown the file.
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        let within = at.checked_add(bytes.len() as u64).is_some_and(|end| end <= self.known.load(Ordering::Acquire));
        if !within && let Some(past) = Fault::past_the_end(at, bytes.len(), self.len()) {
            return Err(past);
        }
        os::write_at(&self.file, bytes, at).map_err(|error| fault(&error))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let file = self.len();
        self.grow_known(file, len)
    }

    /// Without asking the length again: `was` is what the caller has just asked, held equal to an ask in a build
    /// with checks ([`system::File::grow_from`]). That ask is the check's, and counted as any other.
    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        debug_assert_eq!(was, self.len(), "grown from a length the file does not have");
        self.grow_known(was, len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        if at.checked_add(len).is_none_or(|end| end > self.len()) {
            return Err(Fault::PastTheEnd { at, len, file: self.len() });
        }
        os::punch(&self.file, at, len).map_err(|error| fault(&error))
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        let file = self.len();
        if len > file {
            return Err(Fault::PastTheEnd { at: len, len: 0, file });
        }
        self.file.set_len(len).map_err(|error| fault(&error))?;
        self.known.store(len, Ordering::Release);
        Ok(())
    }

    fn sync(&mut self) -> Result<(), Fault> {
        if !self.syncs {
            return Ok(());
        }
        let began = std::time::Instant::now();
        let done = self.file.sync_all().map_err(|error| fault(&error));
        SYNCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // A data file here is over a gibibyte and a segment at most 16 MiB: a sync of the first is a checkpoint's.
        if self.file.metadata().is_ok_and(|about| about.len() > 64 << 20) {
            BIG_SYNCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        SYNC_NANOS.fetch_add(began.elapsed().as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
        done
    }

    fn syncs(&self) -> bool {
        self.syncs
    }
}

/// A run of words of shared memory: the lock file's, or a block of reader slots.
pub struct Words {
    map: Arc<Map>,
    /// Where the run begins in the mapping, in words.
    first: usize,
    words: usize,
}

impl std::fmt::Debug for Words {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Words").field("first", &self.first).field("words", &self.words).finish_non_exhaustive()
    }
}

impl Words {
    fn word(&self, word: usize) -> &AtomicU64 {
        assert!(word < self.words, "word {word} of {} is asked for", self.words);
        self.map.word(self.first + word)
    }
}

impl Shared for Words {
    fn words(&self) -> usize {
        self.words
    }

    fn load(&self, word: usize) -> u64 {
        self.word(word).load(Ordering::SeqCst)
    }

    fn store(&self, word: usize, value: u64) {
        self.word(word).store(value, Ordering::SeqCst);
    }

    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.word(word).compare_exchange(current, new, Ordering::SeqCst, Ordering::SeqCst)
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        self.word(word).fetch_add(more, Ordering::SeqCst)
    }
}

/// A file mapped shared, readable and writable, from its first byte.
struct Map {
    at: *mut std::ffi::c_void,
    len: usize,
}

// SAFETY: the mapping is memory every process may write at any time; it is only ever reached as `AtomicU64`s, which
// may be shared between threads, and the pointer is not otherwise dereferenced.
unsafe impl Send for Map {}
// SAFETY: as for `Send`.
unsafe impl Sync for Map {}

impl Map {
    /// Map the first `len` bytes of `file`, which it has.
    fn of(file: &File, len: usize) -> io::Result<Map> {
        os::map(file, len).map(|at| Map { at, len })
    }

    fn word(&self, word: usize) -> &AtomicU64 {
        assert!((word + 1) * 8 <= self.len, "word {word} is past the mapping of {} bytes", self.len);
        // SAFETY: the word lies in the mapping, which is page-aligned and so eight-byte aligned at every multiple
        // of eight, and is valid until `self` drops. Every process reaches it only as an `AtomicU64`.
        unsafe { &*self.at.cast::<AtomicU64>().add(word) }
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        os::unmap(self.at, self.len);
    }
}

/// One process's hold on one database directory.
pub struct Directory {
    dir: PathBuf,
    me: u64,
    /// The opens whose locks this process may hold: the writer lock's, the recovery lock's, its own, and another
    /// process's own while it is asked whether that process is there.
    opens: HashMap<Lock, File>,
    /// The locks it holds.
    held: HashSet<Lock>,
    /// The lock file's memory once it has been asked for: what a wait and a wake are on.
    lock: Option<Arc<Map>>,
    /// Whether its own file has its own name yet: it has once its lock has first been held.
    named: bool,
    /// What a wait sleeps on and a wake wakes, where the system needs more than the word's address.
    waker: os::Waker,
    /// Whether a sync of a file or of the directory puts anything on the medium.
    syncs: bool,
    /// Whether it was opened to read, and changes nothing ([`Directory::open_reading`]).
    reading: bool,
}

impl Drop for Directory {
    /// Each lock is unlocked, and then its file closed: a child being started has a copy of every descriptor until it
    /// replaces itself, and a lock only closed is held for that long (`docs/design.md`, Concurrency).
    fn drop(&mut self) {
        // A file never given its name, its naming refused (a filesystem with no links on Windows, or the name
        // another's), is removed while its lock is held, as a dead starter's is (`tidy`): nothing is left behind.
        if !self.named {
            let _ = tidied(&self.path(&unnamed(self.me)));
        }
        for file in self.opens.values() {
            let _ = os::unlock(file);
        }
    }
}

impl std::fmt::Debug for Directory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Directory").field("dir", &self.dir).field("me", &self.me).finish_non_exhaustive()
    }
}

/// How many words the header of an own file is, before its blocks of slots.
const HEADER: u64 = 1;

impl Directory {
    /// The database in `dir`, made if it is not there, and this process in it: its own file made, under a number
    /// no process there has. Its own lock is not taken: the kernel takes it, as opening says.
    ///
    /// # Errors
    ///
    /// What the system could not do.
    pub fn open(dir: &Path) -> io::Result<Directory> {
        fs::create_dir_all(dir)?;
        // Made under a name nobody lists, and given its own once its lock is held (`lock`): under its own name
        // unlocked, it would be a gone process's to anyone who asked, and forgotten.
        // Locked as soon as it is made, so that a `.new` that another can lock is a dead starter's. A tidier that
        // locked it first removes it before it lets go, so the starter, once it holds the lock, finds whether the
        // name is still its file's, and draws again if not.
        let (me, file) = loop {
            let number = drawn();
            if dir.join(own(number)).exists() {
                continue;
            }
            let path = dir.join(unnamed(number));
            let file = match os::options().read(true).write(true).create_new(true).open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            if os::take(&file, false, false)? && os::same(&file, &path)? {
                break (number, file);
            }
        };
        tidy(dir, me)?;
        let opens = HashMap::from([(Lock::Own, file)]);
        let waker = os::Waker::new(dir);
        Ok(Directory {
            dir: dir.to_path_buf(),
            me,
            named: false,
            opens,
            held: HashSet::new(),
            lock: None,
            waker,
            syncs: true,
            reading: false,
        })
    }

    /// The database in `dir`, opened to read and change nothing, as a file system mounted read-only has it
    /// (`docs/design.md`, Read-only media): the directory is not made, no file is made, locked or removed, and the
    /// data file and the journal's segments are opened only to read. What would change the directory, a segment
    /// made or deleted, the lock file, a lock, a slot, a gone process forgotten or a sync of the directory, is
    /// refused as such a file system refuses it, and asked of nothing. It is for the kernel's open that writes
    /// nothing (`hardwood_kernel::commit::Unlocked`), which asks for none of them.
    ///
    /// # Errors
    ///
    /// What the system answers of the directory: that it is not there, among others.
    pub fn open_reading(dir: &Path) -> io::Result<Directory> {
        if !fs::metadata(dir)?.is_dir() {
            return Err(io::Error::from(io::ErrorKind::NotADirectory));
        }
        Ok(Directory {
            dir: dir.to_path_buf(),
            me: drawn(),
            // Nothing of its own is there, to be named or tidied.
            named: true,
            opens: HashMap::new(),
            held: HashSet::new(),
            lock: None,
            waker: os::Waker::new(dir),
            syncs: true,
            reading: true,
        })
    }

    /// The same, as a system that does not sync: design.md's one unsafe mode, `test_no_sync`, for tests. A sync of a
    /// file or of the directory returns without writing, so what is written lasts a process's death, the system
    /// keeping it, and not a loss of power, of which nothing is promised. A database made through it says so in its
    /// data file's header, and is opened only through another such ([`File::syncs`](system::File::syncs)).
    #[must_use]
    pub fn without_sync(mut self) -> Directory {
        self.syncs = false;
        self
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// What this process's own file is called now.
    fn own_name(&self) -> String {
        if self.named { own(self.me) } else { unnamed(self.me) }
    }

    fn file(&self, name: &str, make: bool) -> io::Result<File> {
        os::options().read(true).write(!self.reading).create(make && !self.reading).open(self.path(name))
    }

    /// Refused, where it is opened to read: what a file system mounted read-only answers a change.
    fn changes(&self) -> Result<(), Fault> {
        match self.reading {
            true => Err(Fault::Io(os::READ_ONLY)),
            false => Ok(()),
        }
    }

    /// The open whose lock `which` is, opened if this process has none. Nothing for another process's own file
    /// that is not there.
    fn open_of(&mut self, which: Lock) -> io::Result<Option<&File>> {
        if !self.opens.contains_key(&which) {
            let opened = match which {
                Lock::Writer => Some(self.file("writer", true)?),
                Lock::Recovery => Some(self.file("recovery", true)?),
                Lock::Sync => Some(self.file("sync", true)?),
                Lock::Own => Some(self.file(&self.own_name(), false)?),
                Lock::Of(other) => match self.file(&own(other), false) {
                    Ok(file) => Some(file),
                    Err(error) if os::gone(&error) => None,
                    Err(error) => return Err(error),
                },
            };
            match opened {
                Some(file) => drop(self.opens.insert(which, file)),
                None => return Ok(None),
            }
        }
        Ok(self.opens.get(&which))
    }
}

/// Remove every own file still unnamed that is not this process's and whose lock is free: its starter died
/// before it took its own lock. It is removed while its lock is held, so that a starter that locks it after finds
/// its name gone and draws again.
fn tidy(dir: &Path, me: u64) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
        // A forgotten process's file that could not be removed when it was forgotten: nobody's, removed once nothing
        // keeps a view of it.
        if name.to_str().and_then(|name| name.strip_prefix("own-")?.strip_suffix(".gone")).is_some() {
            tidied(&dir.join(&name))?;
            continue;
        }
        let Some(number) = name
            .to_str()
            .and_then(|name| name.strip_prefix("own-")?.strip_suffix(".new").map(str::to_owned))
            .and_then(|hex| u64::from_str_radix(&hex, 16).ok())
        else {
            continue;
        };
        if number == me {
            continue;
        }
        let path = dir.join(unnamed(number));
        let file = match os::options().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if os::gone(&error) => continue,
            Err(error) => return Err(error),
        };
        if os::take(&file, true, false)? {
            tidied(&path)?;
            os::unlock(&file)?;
        }
    }
    Ok(())
}

/// Remove a gone process's file, if it is there and can be removed: removing it is tidying, and one that cannot be yet,
/// or that another is removing, is left for the next opener (`docs/design.md`, Concurrency).
fn tidied(path: &Path) -> io::Result<()> {
    match os::remove(path) {
        Err(error) if !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) => Err(error),
        _ => Ok(()),
    }
}

fn own(number: u64) -> String {
    format!("own-{number:016x}")
}

/// What a forgotten process's own file is called where it could not be removed yet: a name `others` does not list.
fn gone(number: u64) -> String {
    format!("own-{number:016x}.gone")
}

/// What a process's own file is called until its lock is held: a name `others` does not list.
fn unnamed(number: u64) -> String {
    format!("own-{number:016x}.new")
}

fn segment_name(number: u64) -> String {
    format!("journal-{number:016x}")
}

/// A number no one could guess: the clock's nanoseconds, the process's id and an address, mixed.
fn drawn() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
    let here = &raw const now as usize as u64;
    let mut x = (now as u64) ^ (u64::from(std::process::id()) << 32) ^ here.rotate_left(17);
    // A finaliser, so that numbers drawn close in time are far apart.
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

impl System for Directory {
    type File = Handle;
    type Shared = Words;

    fn data(&mut self) -> Result<Handle, Fault> {
        self.file("data", true).map(|file| Handle::of(file, true, self.syncs)).map_err(|error| fault(&error))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        let mut numbers = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|error| fault(&error))? {
            let entry = entry.map_err(|error| fault(&error))?;
            let name = entry.file_name();
            if let Some(hex) = name.to_str().and_then(|name| name.strip_prefix("journal-"))
                && let Ok(number) = u64::from_str_radix(hex, 16)
            {
                numbers.push(number);
            }
        }
        numbers.sort_unstable();
        Ok(numbers)
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Handle>, Fault> {
        if make {
            self.changes()?;
        }
        match self.file(&segment_name(number), make) {
            Ok(file) => Ok(Some(Handle::of(file, false, self.syncs))),
            Err(error) if os::gone(&error) => Ok(None),
            Err(error) => Err(fault(&error)),
        }
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.changes()?;
        match fs::remove_file(self.path(&segment_name(number))) {
            Err(error) if !os::gone(&error) => Err(fault(&error)),
            _ => Ok(()),
        }
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.changes()?;
        if !self.syncs {
            return Ok(());
        }
        os::sync_directory(&self.dir).map_err(|error| fault(&error))
    }

    fn shared(&mut self, words: usize) -> Result<Words, Fault> {
        self.changes()?;
        let file = self.file("lock", true).map_err(|error| fault(&error))?;
        let len = (words * 8) as u64;
        let has = file.metadata().map_err(|error| fault(&error))?.len();
        match has {
            0 => file.set_len(len).map_err(|error| fault(&error))?,
            has if has != len => return Err(Fault::Words { asked: words as u64, has: has / 8 }),
            _ => {}
        }
        let map = match &self.lock {
            Some(map) if map.len == words * 8 => Arc::clone(map),
            _ => Arc::new(Map::of(&file, words * 8).map_err(|error| fault(&error))?),
        };
        self.lock = Some(Arc::clone(&map));
        Ok(Words { map, first: 0, words })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Words>, Fault> {
        self.changes()?;
        let mine = of == self.me;
        let name = if mine { self.own_name() } else { own(of) };
        let file = match self.file(&name, false) {
            Ok(file) => file,
            Err(error) if os::gone(&error) => return Ok(None),
            Err(error) => return Err(fault(&error)),
        };
        let has = file.metadata().map_err(|error| fault(&error))?.len();
        let end = (HEADER + (u64::from(block) + 1) * words as u64) * 8;
        if has >= HEADER * 8 {
            let mut header = [0; 8];
            os::read_at(&file, &mut header, 0).map_err(|error| fault(&error))?;
            let said = u64::from_le_bytes(header);
            if said != 0 && said != words as u64 {
                return Err(Fault::Words { asked: words as u64, has: said });
            }
        }
        if has < end {
            if !mine {
                return Ok(None);
            }
            file.set_len(end).map_err(|error| fault(&error))?;
            os::write_at(&file, &(words as u64).to_le_bytes(), 0).map_err(|error| fault(&error))?;
        }
        let map = match Map::of(&file, end as usize) {
            Ok(map) => Arc::new(map),
            // Opened, and then removed as a gone process's.
            Err(error) if !mine && os::gone(&error) => return Ok(None),
            Err(error) => return Err(fault(&error)),
        };
        Ok(Some(Words { map, first: (HEADER as usize) + block as usize * words, words }))
    }

    fn me(&self) -> u64 {
        self.me
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        let mut numbers = Vec::new();
        for entry in fs::read_dir(&self.dir).map_err(|error| fault(&error))? {
            let entry = entry.map_err(|error| fault(&error))?;
            let name = entry.file_name();
            if let Some(hex) = name.to_str().and_then(|name| name.strip_prefix("own-"))
                && let Ok(number) = u64::from_str_radix(hex, 16)
                && number != self.me
            {
                numbers.push(number);
            }
        }
        numbers.sort_unstable();
        Ok(numbers)
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.changes()?;
        let path = self.path(&own(other));
        match os::remove(&path) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
                // Not removable yet: on Windows, while a writer elsewhere keeps a view of its slots on a file system
                // that refuses to remove a file another process maps, or while the file is read-only (`os::remove`
                // keeps the attribute, where std's remove ignores it). Given a name `others` does not list, so that the
                // writer, listing again, lets it go, and a later tidy removes it. Where the remove is refused for
                // permission, no refusal of the rename is known but for permission or a file gone: a directory
                // read-only or sticky refuses both alike, and Windows renames a file read-only or mapped. Any other is
                // passed up all the same, and no input reaches it (#334's mutant of this guard, read on three systems).
                match fs::rename(&path, self.path(&gone(other))) {
                    Err(error)
                        if !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied) =>
                    {
                        Err(fault(&error))
                    }
                    _ => Ok(()),
                }
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(fault(&error)),
            _ => Ok(()),
        }
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.changes()?;
        assert!(!self.held.contains(&which), "{which:?} is asked for by the process that holds it");
        // Its own file is locked from when it was made: taking its lock gives it its name, and asks nothing more.
        let made_locked = which == Lock::Own && !self.named;
        let Some(file) = self.open_of(which).map_err(|error| fault(&error))? else {
            // An own file listed and gone when it is opened belonged to a process that has closed: free.
            return Ok(true);
        };
        let taken = made_locked || os::take(file, how == How::Shared, wait).map_err(|error| fault(&error))?;
        if taken {
            if which == Lock::Own && !self.named {
                // Held, it is given its own name, where others look: it is found only ever locked, since the name is
                // moved to the file this process holds the lock of, and is never a file of its own (#318). Refused,
                // the lock is not taken, and the file keeps the name nobody lists.
                os::rename_new(&self.path(&unnamed(self.me)), &self.path(&own(self.me)))
                    .map_err(|error| fault(&error))?;
                self.named = true;
            }
            self.held.insert(which);
        }
        Ok(taken)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.held.remove(&which);
        let Some(file) = self.opens.get(&which) else { return Ok(()) };
        os::unlock(file).map_err(|error| fault(&error))?;
        // Another process's file is opened only to ask, and closed once asked.
        if let Lock::Of(_) = which {
            self.opens.remove(&which);
        }
        Ok(())
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        let Some(map) = &self.lock else { return Ok(()) };
        self.waker.wait(word, map.word(word), while_it_holds, at_most).map_err(|error| fault(&error))
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        if let Some(map) = &self.lock {
            self.waker.wake(word, map.word(word)).map_err(|error| fault(&error))?;
        }
        Ok(())
    }

    fn now(&self) -> u64 {
        os::now()
    }
}

#[cfg(test)]
mod tests {
    use hardwood_kernel::hash;
    use hardwood_kernel::system::{File as _, How, Lock, System};

    use super::{Directory, Handle, os};

    /// A file made and held open under `from` in a directory of its own, with another file under `taken`.
    fn two_files(name: &str) -> (std::path::PathBuf, std::fs::File) {
        let dir = std::env::temp_dir().join(format!("hardwood-renamed-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("made");
        let file = os::options().read(true).write(true).create_new(true).open(dir.join("from")).expect("made");
        std::fs::write(dir.join("taken"), b"another's").expect("made");
        (dir, file)
    }

    /// A process's own file is given its name by moving the name to the file it holds open, and never onto a name
    /// another file has: refused there, with the file still under its old name and the other untouched.
    #[test]
    fn a_name_is_given_to_the_file_held_open_and_never_taken_from_another() {
        let (dir, file) = two_files("new");
        let err = os::rename_new(&dir.join("from"), &dir.join("taken")).expect_err("the name is another's");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(os::same(&file, &dir.join("from")).map_err(|error| error.kind()), Ok(true));
        assert_eq!(std::fs::read(dir.join("taken")).expect("there"), b"another's");
        os::rename_new(&dir.join("from"), &dir.join("to")).expect("the name is nobody's");
        assert_eq!(os::same(&file, &dir.join("to")).map_err(|error| error.kind()), Ok(true));
        assert!(!dir.join("from").exists(), "the old name is gone");
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where a filesystem has no rename that never replaces, the rename after a look refuses a name that is there, and
    /// moves the name to the file held open where it is not.
    #[cfg(unix)]
    #[test]
    fn a_rename_after_looking_refuses_a_name_that_is_there() {
        let (dir, file) = two_files("looked");
        let err = os::rename_after_looking(&dir.join("from"), &dir.join("taken")).expect_err("the name is another's");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(dir.join("taken")).expect("there"), b"another's");
        os::rename_after_looking(&dir.join("from"), &dir.join("to")).expect("the name is nobody's");
        assert_eq!(os::same(&file, &dir.join("to")).map_err(|error| error.kind()), Ok(true));
        assert!(!dir.join("from").exists(), "the old name is gone");
        drop(file);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two openers of one number, where the filesystem has no rename that never replaces: the look and the rename are
    /// made while the opener holds the only unnamed file of its number, which is made only if it is not there. So the
    /// second cannot make its own until the first's is renamed, and then its look finds the first's name. Walked
    /// through by hand at each point the two could meet.
    #[cfg(unix)]
    #[test]
    fn two_openers_of_one_number_never_both_rename_after_looking() {
        let dir = std::env::temp_dir().join(format!("hardwood-one-number-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("made");
        let (unnamed, named) = (dir.join(super::unnamed(7)), dir.join(super::own(7)));
        let make = || os::options().read(true).write(true).create_new(true).open(&unnamed);
        let first = make().expect("the first makes it");
        // Both looked and found the name free; the second cannot make the file the look and the rename are made under.
        assert_eq!(make().map(|_| ()).map_err(|error| error.kind()), Err(std::io::ErrorKind::AlreadyExists));
        os::rename_after_looking(&unnamed, &named).expect("the first is named");
        // The first's unnamed file is gone, so the second makes its own: and its look finds the first's name.
        let second = make().expect("the second makes it now");
        let err = os::rename_after_looking(&unnamed, &named).expect_err("the name is the first's");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(os::same(&first, &named).map_err(|error| error.kind()), Ok(true));
        assert_eq!(os::same(&second, &unnamed).map_err(|error| error.kind()), Ok(true));
        drop((first, second));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A process whose own name another file has when it takes its own lock is refused, and is not listed: its file
    /// keeps the name nobody lists, and the other is untouched.
    #[test]
    fn an_own_lock_is_refused_where_the_own_name_is_another_file_s() {
        let dir = std::env::temp_dir().join(format!("hardwood-own-taken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut taken = Directory::open(&dir).expect("it opens");
        let name = dir.join(super::own(taken.me()));
        std::fs::write(&name, b"another's").expect("made");
        assert!(taken.lock(Lock::Own, How::Exclusive, false).is_err(), "the name is another's");
        // Refused, the lock is not held: it is asked for again, and refused again while the name is another's.
        assert!(taken.lock(Lock::Own, How::Exclusive, false).is_err(), "asked again, the name is still another's");
        assert!(dir.join(super::unnamed(taken.me())).exists(), "its file keeps the name nobody lists");
        assert_eq!(std::fs::read(&name).expect("there"), b"another's");
        let unnamed = dir.join(super::unnamed(taken.me()));
        drop(taken);
        assert!(!unnamed.exists(), "closed, a file never named is not left behind");
        assert_eq!(std::fs::read(&name).expect("there"), b"another's");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file of the real system takes CRC32C as the format does, on inputs drawn at random and their every length to
    /// past a page, begun from nothing and from a sum: the page store holds every page it reads to it.
    #[test]
    fn a_file_takes_the_format_s_crc32c() {
        let path = std::env::temp_dir().join(format!("hardwood-sums-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("made");
        let handle = Handle::of(file, false, true);
        let mut state = 0x6861_7264_776f_6f64_u64;
        let input: Vec<u8> = (0..4200)
            .map(|_| {
                state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                (state >> 56) as u8
            })
            .collect();
        for len in 0..=input.len() {
            for before in [0, 0x1234_5678] {
                let took = handle.crc32c(before, &input[..len]);
                assert_eq!(took, hash::crc32c(before, &input[..len]), "{len} bytes after {before:#x}");
            }
        }
        drop(handle);
        let _ = std::fs::remove_file(path);
    }

    /// What a process held is free as it closes the database, while a child it is starting has copies of what it had
    /// open: here, copies of its descriptors.
    #[test]
    fn a_closed_database_s_locks_are_free_though_a_copy_of_each_is_open() {
        let dir = std::env::temp_dir().join(format!("hardwood-unlocks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut closes = Directory::open(&dir).expect("it opens");
        for which in [Lock::Writer, Lock::Sync, Lock::Recovery, Lock::Own] {
            assert_eq!(closes.lock(which, How::Exclusive, true), Ok(true));
        }
        let of = closes.me();
        let copies: Vec<_> = closes.opens.values().map(|file| file.try_clone().expect("it is copied")).collect();
        assert_eq!(copies.len(), 4);
        let mut asks = Directory::open(&dir).expect("it opens");
        assert_eq!(asks.lock(Lock::Of(of), How::Shared, false), Ok(false));
        drop(closes);
        for (which, how) in [
            (Lock::Writer, How::Exclusive),
            (Lock::Sync, How::Exclusive),
            (Lock::Recovery, How::Exclusive),
            (Lock::Of(of), How::Shared),
        ] {
            assert_eq!(asks.lock(which, how, false), Ok(true), "{which:?}");
        }
        drop((asks, copies));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A handle whose map covers less of the file than is read reads what the map covers through it and the rest
    /// with `pread`, a read that runs past the map's end included, each as written.
    #[cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn what_lies_past_the_map_is_read_with_pread() {
        use hardwood_kernel::system::File as _;
        use std::os::unix::fs::FileExt;
        use std::sync::atomic::AtomicU64;

        let path = std::env::temp_dir().join(format!("hardwood-past-the-map-{}", std::process::id()));
        let file = std::fs::File::create_new(&path).expect("it is made");
        let bytes: Vec<u8> = (0..1_u32 << 20).map(|at| (at / 4096 + at % 251) as u8).collect();
        file.write_all_at(&bytes, 0).expect("it is written");
        let map = super::mapped::Mapped::reserve(&file, 1 << 16, 1 << 12).map(std::sync::Arc::new);
        assert!(map.is_some());
        let handle = super::Handle { file, map, known: AtomicU64::new(1 << 20), syncs: true, asked: AtomicU64::new(0) };
        for at in [0, (1 << 16) - 4096, (1 << 16) - 2048, 1 << 16, (1 << 19) + 7, (1 << 20) - 4096] {
            let mut page = vec![0; 4096];
            assert_eq!(handle.copy_out(at, &mut page), Ok(()), "{at}");
            assert!(page == bytes[at as usize..at as usize + 4096], "{at}");
        }
        drop(handle);
        let _ = std::fs::remove_file(path);
    }

    /// A read the map covers, within the length last seen, is made through the map and asks nothing of the file:
    /// here a handle's map is of one file and the handle another, shorter and of other bytes, and a read the map
    /// covers is the first's, past the second's end included, and one it does not is answered by the second.
    #[cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]
    #[test]
    fn a_read_the_map_covers_is_made_through_it() {
        use hardwood_kernel::system::File as _;
        use std::os::unix::fs::FileExt;
        use std::sync::atomic::AtomicU64;

        let made = |name: &str, byte: u8, len: usize| {
            let path = std::env::temp_dir().join(format!("hardwood-through-the-map-{name}-{}", std::process::id()));
            let file = std::fs::File::create_new(&path).expect("it is made");
            file.write_all_at(&vec![byte; len], 0).expect("it is written");
            (path, file)
        };
        let ((mapped, of_the_map), (read, of_the_handle)) = (made("mapped", 1, 1 << 17), made("read", 2, 1 << 15));
        let map = super::mapped::Mapped::reserve(&of_the_map, 1 << 16, 1 << 12).map(std::sync::Arc::new);
        let handle = super::Handle {
            file: of_the_handle,
            map,
            known: AtomicU64::new(1 << 16),
            syncs: true,
            asked: AtomicU64::new(0),
        };
        // Past the second's end first, the first to the end last seen: a read that asked the length would be refused,
        // and would then hold the handle to the second's length.
        for at in [(1 << 16) - 4096, 1 << 15, 0] {
            let mut page = vec![0; 4096];
            assert_eq!(handle.copy_out(at, &mut page), Ok(()), "{at}");
            assert_eq!(page, vec![1; 4096], "{at}");
        }
        let mut page = vec![0; 4096];
        let past = super::Fault::PastTheEnd { at: 1 << 16, len: 4096, file: 1 << 15 };
        assert_eq!(handle.copy_out(1 << 16, &mut page), Err(past), "the map does not cover it");
        drop((handle, of_the_map));
        let _ = (std::fs::remove_file(mapped), std::fs::remove_file(read));
    }

    /// The system's error is told as the kernel's: a full disk as full, any other code as itself, and an error with
    /// no code as -1.
    #[test]
    fn the_system_s_error_is_told_as_the_kernel_s() {
        use super::{Fault, fault};
        // ENOSPC on Unix, ERROR_DISK_FULL on Windows; EIO, and ERROR_ACCESS_DENIED.
        let (full, other) = if cfg!(windows) { (112, 5) } else { (28, 5) };
        assert_eq!(fault(&std::io::Error::from_raw_os_error(full)), Fault::Full);
        assert_eq!(fault(&std::io::Error::from_raw_os_error(other)), Fault::Io(other));
        assert_eq!(fault(&std::io::Error::other("no code")), Fault::Io(-1));
    }

    /// A read with `pread` that the system refuses is told as its error, a directory's here, and one cut short by a
    /// file shorter than it says it is, as a file of the kernel's on Linux may be, as past the end.
    #[cfg(unix)]
    #[test]
    fn a_read_refused_is_the_system_s_error_and_one_cut_short_past_the_end() {
        use hardwood_kernel::system::File as _;
        use std::sync::atomic::AtomicU64;
        let of = |file: std::fs::File| super::Handle {
            file,
            map: None,
            known: AtomicU64::new(0),
            syncs: true,
            asked: AtomicU64::new(0),
        };
        let dir = std::fs::File::open(std::env::temp_dir()).expect("it opens");
        let mut byte = [0; 1];
        if std::fs::metadata(std::env::temp_dir()).expect("it is there").len() > 0 {
            let refused = of(dir).copy_out(0, &mut byte);
            assert!(matches!(refused, Err(super::Fault::Io(code)) if code > 0), "{refused:?}");
        }
        // Said to be a page long, and holding a line.
        let short = std::path::Path::new("/sys/devices/system/cpu/online");
        if cfg!(target_os = "linux") && short.exists() {
            let mut page = vec![0; 4096];
            let handle = of(std::fs::File::open(short).expect("it opens"));
            assert_eq!(handle.len(), 4096);
            assert_eq!(handle.copy_out(0, &mut page), Err(super::Fault::PastTheEnd { at: 0, len: 4096, file: 4096 }));
        }
    }

    /// A map of the lock file or of slots let go of gives back what it held: more maps made and let go of, one after
    /// another, than the system lets a process hold at once, are each made.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_map_of_words_let_go_of_is_given_back() {
        let most: usize = std::fs::read_to_string("/proc/sys/vm/max_map_count")
            .expect("it is read")
            .trim()
            .parse()
            .expect("a number");
        // Where the system lets a process hold maps without number, as some systems set it, the maps a leak would
        // hold are more than a check can make in its time.
        if most > 1 << 22 {
            eprintln!("a process may hold {most} maps here, too many to make one past them");
            return;
        }
        let path = std::env::temp_dir().join(format!("hardwood-words-given-back-{}", std::process::id()));
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("made");
        file.set_len(4096).expect("it grows");
        for n in 0..=most {
            drop(super::Map::of(&file, 4096).unwrap_or_else(|error| panic!("map {n} of {most}: {error}")));
        }
        drop(file);
        let _ = std::fs::remove_file(path);
    }
}

mod crc32c;

pub use crc32c::crc32c;

#[cfg(unix)]
#[path = "unix.rs"]
mod os;

#[cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod mapped;

/// Where no map is built, there is none: every read is made with `pread`.
#[cfg(not(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64"))))]
mod mapped {
    #[derive(Debug)]
    pub(crate) enum Mapped {}

    pub(crate) const FAULTED: i32 = -1;

    impl Mapped {
        pub(crate) fn of(_: &std::fs::File) -> Option<std::sync::Arc<Mapped>> {
            None
        }

        pub(crate) fn covers(&self, _: u64, _: usize) -> bool {
            match *self {}
        }

        pub(crate) fn copy_out(&self, _: u64, _: &mut [u8]) -> Result<(), ()> {
            match *self {}
        }
    }
}

#[cfg(windows)]
#[path = "windows.rs"]
mod os;
