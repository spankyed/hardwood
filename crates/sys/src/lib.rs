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
//! and `flock` on the other Unix systems, each of a whole file, held by the open and let go by unlocking it. Every
//! file is opened close-on-exec, which the standard library does on every Unix system.
//!
//! **The lock file's memory** is the `lock` file mapped shared, a word an [`AtomicU64`]: every process that maps the
//! file reaches the same memory, and after the machine restarts it is what the file was last written as, which the
//! kernel never reads before it has laid it out. **Reader slots** are the same in a process's own file: a header word
//! that says how many words a block is, and the blocks after it.
//!
//! **Wake** is a futex on the word's address on Linux, shared between processes since the mapping is. Elsewhere a
//! wait sleeps a moment and returns, which the contract allows (a wait may return for no reason), and a wake does
//! nothing: what macOS's own wait on an address and Windows's named events give is owed (`docs/plan.md`).
//!
//! **The clock** is the system's monotonic clock, which is one clock for every process on the machine.
//!
//! **A process's number** is drawn at random once its own file is made with that name and no other process has
//! one: an own file is made only if its name is new, so two processes never have one number while both are there,
//! and a number used before is drawn again only by chance of one in 2^64. The file is made as `own-<n>.new`, which
//! nobody lists, and is given its own name, by a link, once its lock is first held: found under it, it is always
//! locked by a live process or left by a gone one, and never there unlocked while its process is starting. The
//! `.new` is locked from when it is made; one another opener can lock is a dead starter's, and it removes it,
//! while holding its lock, so that a starter that locks after finds the name gone and draws again.
//!
//! Windows is not here yet: on it this crate has nothing.

#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_kernel::system::{self, Fault, How, Lock, Shared, System};

/// What the system's error is, as the kernel is told it.
fn fault(error: &io::Error) -> Fault {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => Fault::Full,
        Some(code) => Fault::Io(code),
        None => Fault::Io(libc::EIO),
    }
}

/// A file of the database, as one open of it.
#[derive(Debug)]
pub struct Handle {
    file: File,
}

impl system::File for Handle {
    fn len(&self) -> u64 {
        self.file.metadata().map_or(0, |metadata| metadata.len())
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        let file = self.len();
        if let Some(past) = Fault::past_the_end(at, into.len(), file) {
            return Err(past);
        }
        match self.file.read_exact_at(into, at) {
            Ok(()) => Ok(()),
            // Shortened by another process since the length was read: as past the end then.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Err(Fault::PastTheEnd { at, len: into.len() as u64, file: self.len() })
            }
            Err(error) => Err(fault(&error)),
        }
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        if let Some(past) = Fault::past_the_end(at, bytes.len(), self.len()) {
            return Err(past);
        }
        self.file.write_all_at(bytes, at).map_err(|error| fault(&error))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let file = self.len();
        if len < file {
            return Err(Fault::Shrinks { len, file });
        }
        if len == file {
            return Ok(());
        }
        self.file.set_len(len).map_err(|error| fault(&error))
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.file.sync_all().map_err(|error| fault(&error))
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
    at: *mut libc::c_void,
    len: usize,
}

// SAFETY: the mapping is memory every process may write at any time; it is only ever reached as `AtomicU64`s, which
// may be shared between threads, and the pointer is not otherwise dereferenced.
unsafe impl Send for Map {}
// SAFETY: as for `Send`.
unsafe impl Sync for Map {}

impl Map {
    /// Map the first `len` bytes of `file`, which it has.
    fn of(file: &File, len: usize) -> Result<Map, Fault> {
        // SAFETY: the system chooses the address; the descriptor is open for the call; a mapping that fails is
        // reported and not used. A shared mapping outlives the descriptor, so `file` may close after.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if at == libc::MAP_FAILED { Err(fault(&io::Error::last_os_error())) } else { Ok(Map { at, len }) }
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
        // SAFETY: the range is the one `mmap` gave, and no `Words` that reaches it is left: each holds the `Arc`.
        unsafe { libc::munmap(self.at, self.len) };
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
            let file = match OpenOptions::new().read(true).write(true).create_new(true).open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            if lock::take(&file, false, false)? && same(&file, &path)? {
                break (number, file);
            }
        };
        tidy(dir, me)?;
        let opens = HashMap::from([(Lock::Own, file)]);
        Ok(Directory { dir: dir.to_path_buf(), me, named: false, opens, held: HashSet::new(), lock: None })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// What this process's own file is called now.
    fn own_name(&self) -> String {
        if self.named { own(self.me) } else { unnamed(self.me) }
    }

    fn file(&self, name: &str, make: bool) -> io::Result<File> {
        OpenOptions::new().read(true).write(true).create(make).open(self.path(name))
    }

    /// The open whose lock `which` is, opened if this process has none. Nothing for another process's own file
    /// that is not there.
    fn open_of(&mut self, which: Lock) -> io::Result<Option<&File>> {
        if !self.opens.contains_key(&which) {
            let opened = match which {
                Lock::Writer => Some(self.file("writer", true)?),
                Lock::Recovery => Some(self.file("recovery", true)?),
                Lock::Own => Some(self.file(&self.own_name(), false)?),
                Lock::Of(other) => match self.file(&own(other), false) {
                    Ok(file) => Some(file),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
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

/// Whether `path` names the file `file` is an open of: the same device and inode.
fn same(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let open = file.metadata()?;
    match fs::metadata(path) {
        Ok(named) => Ok((named.dev(), named.ino()) == (open.dev(), open.ino())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// Remove every own file still unnamed that is not this process's and whose lock is free: its starter died
/// before it took its own lock. It is removed while its lock is held, so that a starter that locks it after finds
/// its name gone and draws again.
fn tidy(dir: &Path, me: u64) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let name = entry?.file_name();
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
        let file = match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if lock::take(&file, true, false)? {
            match fs::remove_file(&path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            lock::unlock(&file)?;
        }
    }
    Ok(())
}

fn own(number: u64) -> String {
    format!("own-{number:016x}")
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
        self.file("data", true).map(|file| Handle { file }).map_err(|error| fault(&error))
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
        match self.file(&segment_name(number), make) {
            Ok(file) => Ok(Some(Handle { file })),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(fault(&error)),
        }
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        match fs::remove_file(self.path(&segment_name(number))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(fault(&error)),
            _ => Ok(()),
        }
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        File::open(&self.dir).and_then(|dir| dir.sync_all()).map_err(|error| fault(&error))
    }

    fn shared(&mut self, words: usize) -> Result<Words, Fault> {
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
            _ => Arc::new(Map::of(&file, words * 8)?),
        };
        self.lock = Some(Arc::clone(&map));
        Ok(Words { map, first: 0, words })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Words>, Fault> {
        let mine = of == self.me;
        let name = if mine { self.own_name() } else { own(of) };
        let file = match self.file(&name, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(fault(&error)),
        };
        let has = file.metadata().map_err(|error| fault(&error))?.len();
        let end = (HEADER + (u64::from(block) + 1) * words as u64) * 8;
        if has >= HEADER * 8 {
            let mut header = [0; 8];
            file.read_exact_at(&mut header, 0).map_err(|error| fault(&error))?;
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
            file.write_all_at(&(words as u64).to_le_bytes(), 0).map_err(|error| fault(&error))?;
        }
        let map = Arc::new(Map::of(&file, end as usize)?);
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
        match fs::remove_file(self.path(&own(other))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(fault(&error)),
            _ => Ok(()),
        }
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        assert!(!self.held.contains(&which), "{which:?} is asked for by the process that holds it");
        // Its own file is locked from when it was made: taking its lock gives it its name, and asks nothing more.
        let made_locked = which == Lock::Own && !self.named;
        let Some(file) = self.open_of(which).map_err(|error| fault(&error))? else {
            // An own file listed and gone when it is opened belonged to a process that has closed: free.
            return Ok(true);
        };
        let taken = made_locked || lock::take(file, how == How::Shared, wait).map_err(|error| fault(&error))?;
        if taken {
            self.held.insert(which);
            if which == Lock::Own && !self.named {
                // Held, it is given its own name, where others look: it is found only ever locked.
                fs::hard_link(self.path(&unnamed(self.me)), self.path(&own(self.me))).map_err(|error| fault(&error))?;
                fs::remove_file(self.path(&unnamed(self.me))).map_err(|error| fault(&error))?;
                self.named = true;
            }
        }
        Ok(taken)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.held.remove(&which);
        let Some(file) = self.opens.get(&which) else { return Ok(()) };
        lock::unlock(file).map_err(|error| fault(&error))?;
        // Another process's file is opened only to ask, and closed once asked.
        if let Lock::Of(_) = which {
            self.opens.remove(&which);
        }
        Ok(())
    }

    fn wait(&self, word: usize, while_it_holds: u64) -> Result<(), Fault> {
        let Some(map) = &self.lock else { return Ok(()) };
        wake::wait(map.word(word), while_it_holds);
        Ok(())
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        if let Some(map) = &self.lock {
            wake::wake(map.word(word));
        }
        Ok(())
    }

    fn now(&self) -> u64 {
        // SAFETY: all zeroes is a `timespec`, and the call only writes it.
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        // SAFETY: `now` is a valid `timespec` the call writes, and the monotonic clock is always there.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
        (now.tv_sec as u64) * 1000 + (now.tv_nsec as u64) / 1_000_000
    }
}

#[cfg(target_os = "linux")]
mod lock {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    fn set(file: &File, kind: libc::c_int, wait: bool) -> io::Result<bool> {
        // SAFETY: `flock` is a struct of integers, for which all zeroes is a value. Zero is also what an
        // open-file-description lock requires of `l_pid`, and with `l_start` and `l_len` zero the lock covers the file.
        let mut lock: libc::flock = unsafe { std::mem::zeroed() };
        lock.l_type = kind as libc::c_short;
        lock.l_whence = libc::SEEK_SET as libc::c_short;
        let command = if wait { libc::F_OFD_SETLKW } else { libc::F_OFD_SETLK };
        loop {
            // SAFETY: the descriptor is open for as long as `file` is borrowed, and `lock` is a valid `flock` that the
            // call only reads.
            let done = unsafe { libc::fcntl(file.as_raw_fd(), command, &raw const lock) };
            if done == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => {}
                Some(libc::EAGAIN | libc::EACCES) if !wait => return Ok(false),
                _ => return Err(error),
            }
        }
    }

    pub(crate) fn take(file: &File, shared: bool, wait: bool) -> io::Result<bool> {
        set(file, if shared { libc::F_RDLCK } else { libc::F_WRLCK }, wait)
    }

    pub(crate) fn unlock(file: &File) -> io::Result<()> {
        set(file, libc::F_UNLCK, false).map(|_| ())
    }
}

#[cfg(not(target_os = "linux"))]
mod lock {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    fn flock(file: &File, operation: libc::c_int) -> io::Result<bool> {
        loop {
            // SAFETY: the descriptor is open for as long as `file` is borrowed, and `flock` takes nothing else.
            let done = unsafe { libc::flock(file.as_raw_fd(), operation) };
            if done == 0 {
                return Ok(true);
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => {}
                Some(libc::EWOULDBLOCK) if operation & libc::LOCK_NB != 0 => return Ok(false),
                _ => return Err(error),
            }
        }
    }

    pub(crate) fn take(file: &File, shared: bool, wait: bool) -> io::Result<bool> {
        let kind = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
        flock(file, if wait { kind } else { kind | libc::LOCK_NB })
    }

    pub(crate) fn unlock(file: &File) -> io::Result<()> {
        flock(file, libc::LOCK_UN).map(|_| ())
    }
}

#[cfg(target_os = "linux")]
mod wake {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// The futex is the word's low half, which is where a value that changes changes on a little-endian machine,
    /// and every change of the word is a store of the whole word, so a waiter that compares the half and sleeps
    /// misses no change that a wake follows.
    fn low(word: &AtomicU64) -> *const u32 {
        let at = word.as_ptr().cast::<u32>();
        if cfg!(target_endian = "little") { at } else { at.wrapping_add(1) }
    }

    pub(crate) fn wait(word: &AtomicU64, while_it_holds: u64) {
        if word.load(Ordering::SeqCst) != while_it_holds {
            return;
        }
        // A wait comes back after a while whatever happens, since a wake can be lost: the numbers are the truth.
        let timeout = libc::timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        // SAFETY: the address is of a word of a shared mapping that outlives the call, aligned to four; the futex
        // is not private, since other processes wait on it; the timeout outlives the call.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                low(word),
                libc::FUTEX_WAIT,
                while_it_holds as u32,
                &raw const timeout,
                std::ptr::null::<u32>(),
                0,
            )
        };
    }

    pub(crate) fn wake(word: &AtomicU64) {
        // SAFETY: as in `wait`; waking reads nothing but the address.
        unsafe {
            libc::syscall(
                libc::SYS_futex,
                low(word),
                libc::FUTEX_WAKE,
                i32::MAX,
                std::ptr::null::<u32>(),
                std::ptr::null::<u32>(),
                0,
            )
        };
    }
}

#[cfg(not(target_os = "linux"))]
mod wake {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// A moment's sleep and back, unless the word has already changed: the waiter looks again.
    pub(crate) fn wait(word: &AtomicU64, while_it_holds: u64) {
        if word.load(Ordering::SeqCst) == while_it_holds {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    pub(crate) fn wake(_: &AtomicU64) {}
}
