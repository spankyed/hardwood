//! The calls of the real system on Linux, macOS and the other Unix systems.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::atomic::AtomicU64;

/// What a file system mounted read-only answers a change: `EROFS`.
pub(crate) const READ_ONLY: i32 = libc::EROFS;

/// Whether an error code is the system having no room.
pub(crate) fn is_full(code: i32) -> bool {
    matches!(code, libc::ENOSPC | libc::EDQUOT)
}

/// How a file of the database is opened: close-on-exec, which the standard library does on every Unix system.
pub(crate) fn options() -> OpenOptions {
    OpenOptions::new()
}

pub(crate) fn read_at(file: &File, into: &mut [u8], at: u64) -> io::Result<()> {
    file.read_exact_at(into, at)
}

pub(crate) fn write_at(file: &File, bytes: &[u8], at: u64) -> io::Result<()> {
    file.write_all_at(bytes, at)
}

/// Give back the room of `len` bytes at `at`, the file as long as it was: `fallocate` punching a hole.
#[cfg(target_os = "linux")]
pub(crate) fn punch(file: &File, at: u64, len: u64) -> io::Result<()> {
    let (Ok(at), Ok(len)) = (libc::off_t::try_from(at), libc::off_t::try_from(len)) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    loop {
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and the call takes nothing else.
        let done = unsafe {
            libc::fallocate(file.as_raw_fd(), libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE, at, len)
        };
        if done == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// Give back the room of `len` bytes at `at`, the file as long as it was: `F_PUNCHHOLE`, which APFS has.
#[cfg(target_vendor = "apple")]
pub(crate) fn punch(file: &File, at: u64, len: u64) -> io::Result<()> {
    let (Ok(at), Ok(len)) = (libc::off_t::try_from(at), libc::off_t::try_from(len)) else {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    };
    let hole = libc::fpunchhole_t { fp_flags: 0, reserved: 0, fp_offset: at, fp_length: len };
    loop {
        // SAFETY: the descriptor is open for as long as `file` is borrowed, and `hole` is a valid `fpunchhole_t`
        // that the call only reads.
        let done = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PUNCHHOLE, &raw const hole) };
        if done == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            return Err(error);
        }
    }
}

/// No other Unix system is asked: it has no call this kernel relies on.
#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(crate) fn punch(_: &File, _: u64, _: u64) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// What a wait sleeps on: on Unix the word's own address, so nothing more.
pub(crate) struct Waker;

impl Waker {
    pub(crate) fn new(_: &Path) -> Waker {
        Waker
    }

    pub(crate) fn wait(&self, _: usize, word: &AtomicU64, while_it_holds: u64, at_most: u64) -> io::Result<()> {
        wait(word, while_it_holds, at_most);
        Ok(())
    }

    pub(crate) fn wake(&self, _: usize, word: &AtomicU64) -> io::Result<()> {
        wake(word);
        Ok(())
    }
}

/// Whether a call just made failed because the name it was given is no file's.
pub(crate) fn gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// Remove the file `path` names.
pub(crate) fn remove(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

/// Whether `path` names the file `file` is an open of: the same device and inode.
pub(crate) fn same(file: &File, path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let open = file.metadata()?;
    match std::fs::metadata(path) {
        Ok(named) => Ok((named.dev(), named.ino()) == (open.dev(), open.ino())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn sync_directory(dir: &Path) -> io::Result<()> {
    File::open(dir).and_then(|dir| dir.sync_all())
}

/// Give the file `from` names the name `to`, which no file has, keeping it the same file: a lock held on an open of
/// it is held under its new name on every filesystem. A link is not that everywhere: a filesystem in user space that
/// is reached by names (libfuse's high-level interface) makes the link a node of its own, whose lock nobody holds
/// (#318). A rename moves the node. [`io::ErrorKind::AlreadyExists`] if `to` is there, with nothing renamed.
pub(crate) fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match rename_never_replacing(from, to) {
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP)) => {
            rename_after_looking(from, to)
        }
        done => done,
    }
}

/// Where the filesystem has no rename that never replaces, a rename once `to` is found not there. No other opener can
/// give a file that name between the look and the rename: the two are made while this one holds the only unnamed file
/// of its number, which an opener makes only if it is not there (`create_new`), and which nobody tidies while it is
/// locked. A second opener of the number makes its own only once this one's is renamed, and its look then finds the
/// name.
pub(crate) fn rename_after_looking(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(to) {
        Ok(_) => Err(io::Error::from(io::ErrorKind::AlreadyExists)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::rename(from, to),
        Err(error) => Err(error),
    }
}

fn path_of(path: &Path) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// On Linux the system call itself, not the C library's wrapper: musl exports no `renameat2`, so a build for a
/// `*-linux-musl` target that names it does not link (issue 337), and the call is one path whatever the C library. A
/// kernel older than 3.15 answers `ENOSYS`, which the caller takes as no such rename.
#[cfg(target_os = "linux")]
fn rename_never_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (path_of(from)?, path_of(to)?);
    // The kernel takes its flags as an unsigned int: given as one, so that the variadic call passes that width.
    let flags: libc::c_uint = libc::RENAME_NOREPLACE;
    // SAFETY: both are paths ended by a zero byte that live across the call, which only reads them; the arguments are
    // those `renameat2(2)` takes, in its order and of its types.
    let done = unsafe {
        libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), flags)
    };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(target_os = "android")]
fn rename_never_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (path_of(from)?, path_of(to)?);
    // SAFETY: both are paths ended by a zero byte that live across the call, which only reads them.
    let done = unsafe {
        libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE as _)
    };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(target_vendor = "apple")]
fn rename_never_replacing(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (path_of(from)?, path_of(to)?);
    // SAFETY: both are paths ended by a zero byte that live across the call, which only reads them.
    let done = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if done == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_never_replacing(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::from_raw_os_error(libc::ENOSYS))
}

/// Map the first `len` bytes of `file` shared, readable and writable.
pub(crate) fn map(file: &File, len: usize) -> io::Result<*mut c_void> {
    // SAFETY: the system chooses the address; the descriptor is open for the call; a mapping that fails is reported
    // and not used. A shared mapping outlives the descriptor, so `file` may close after.
    let at = unsafe {
        libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, file.as_raw_fd(), 0)
    };
    if at == libc::MAP_FAILED { Err(io::Error::last_os_error()) } else { Ok(at) }
}

pub(crate) fn unmap(at: *mut c_void, len: usize) {
    // SAFETY: the range is one `map` gave, and nothing reaches it after: every word of it is reached through the
    // mapping's owner, which is what is dropping it.
    unsafe { libc::munmap(at, len) };
}

/// The monotonic clock, in milliseconds: never set back. On Linux it stands still while the machine is suspended, so
/// a wait for a commit given a time that spans a suspend waits that much longer; on macOS it goes on, so the wait
/// answers none as soon as the machine wakes past its time.
pub(crate) fn now() -> u64 {
    // SAFETY: all zeroes is a `timespec`, and the call only writes it.
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: `now` is a valid `timespec` the call writes, and the monotonic clock is always there.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut now) };
    (now.tv_sec as u64) * 1000 + (now.tv_nsec as u64) / 1_000_000
}

#[cfg(target_os = "linux")]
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

/// Take the lock of a whole file: an open-file-description lock.
#[cfg(target_os = "linux")]
pub(crate) fn take(file: &File, shared: bool, wait: bool) -> io::Result<bool> {
    set(file, if shared { libc::F_RDLCK } else { libc::F_WRLCK }, wait)
}

#[cfg(target_os = "linux")]
pub(crate) fn unlock(file: &File) -> io::Result<()> {
    set(file, libc::F_UNLCK, false).map(|_| ())
}

#[cfg(not(target_os = "linux"))]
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

/// Take the lock of a whole file: `flock`.
#[cfg(not(target_os = "linux"))]
pub(crate) fn take(file: &File, shared: bool, wait: bool) -> io::Result<bool> {
    let kind = if shared { libc::LOCK_SH } else { libc::LOCK_EX };
    flock(file, if wait { kind } else { kind | libc::LOCK_NB })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn unlock(file: &File) -> io::Result<()> {
    flock(file, libc::LOCK_UN).map(|_| ())
}

/// The futex is the word's low half, which is where a value that changes changes on a little-endian machine, and
/// every change of the word is a store of the whole word, so a waiter that compares the half and sleeps misses no
/// change that a wake follows.
#[cfg(target_os = "linux")]
fn low(word: &AtomicU64) -> *const u32 {
    let at = word.as_ptr().cast::<u32>();
    if cfg!(target_endian = "little") { at } else { at.wrapping_add(1) }
}

/// How long a wait sleeps at most, in milliseconds, whatever it was given: it comes back after a while whatever
/// happens, since a wake can be lost and the numbers are the truth.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const A_WHILE: u64 = 100;

#[cfg(target_os = "linux")]
fn wait(word: &AtomicU64, while_it_holds: u64, at_most: u64) {
    use std::sync::atomic::Ordering;
    if word.load(Ordering::SeqCst) != while_it_holds {
        return;
    }
    let timeout = libc::timespec { tv_sec: 0, tv_nsec: (at_most.min(A_WHILE) * 1_000_000) as libc::c_long };
    // SAFETY: the address is of a word of a shared mapping that outlives the call, aligned to four; the futex is not
    // private, since other processes wait on it; the timeout outlives the call.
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

#[cfg(target_os = "linux")]
fn wake(word: &AtomicU64) {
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

/// macOS's wait on an address and its wake, shared between processes, which macOS has from 14.4: looked up when
/// first asked for, so that a system without them still runs, with a moment's sleep in their place.
#[cfg(target_os = "macos")]
mod address {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    pub(super) type Wait = unsafe extern "C" fn(*mut c_void, u64, usize, u32, u32, u64) -> libc::c_int;
    pub(super) type Wake = unsafe extern "C" fn(*mut c_void, usize, u32) -> libc::c_int;

    pub(super) fn calls() -> Option<(Wait, Wake)> {
        static CALLS: OnceLock<Option<(Wait, Wake)>> = OnceLock::new();
        *CALLS.get_or_init(|| {
            // SAFETY: the names are nul-terminated, and the default handle searches every image loaded.
            let (wait, wake) = unsafe {
                (
                    libc::dlsym(libc::RTLD_DEFAULT, c"os_sync_wait_on_address_with_timeout".as_ptr()),
                    libc::dlsym(libc::RTLD_DEFAULT, c"os_sync_wake_by_address_all".as_ptr()),
                )
            };
            if wait.is_null() || wake.is_null() {
                return None;
            }
            // SAFETY: each symbol is the function of that name, whose signature is as declared in
            // <os/os_sync_wait_on_address.h>, which these types are.
            Some(unsafe {
                (std::mem::transmute::<*mut c_void, Wait>(wait), std::mem::transmute::<*mut c_void, Wake>(wake))
            })
        })
    }
}

/// Sleep while the word holds `while_it_holds`, on macOS's wait on an address where it has one, and for a moment
/// where it has not: the waiter looks again either way.
#[cfg(not(target_os = "linux"))]
fn wait(word: &AtomicU64, while_it_holds: u64, at_most: u64) {
    use std::sync::atomic::Ordering;
    if word.load(Ordering::SeqCst) != while_it_holds {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some((wait, _)) = address::calls() {
        // SAFETY: the address is of a word of a shared mapping that outlives the call, aligned to eight, and eight
        // bytes long; the shared flag is what a word other processes wake asks for.
        unsafe {
            wait(
                word.as_ptr().cast(),
                while_it_holds,
                8,
                libc::OS_SYNC_WAIT_ON_ADDRESS_SHARED,
                libc::OS_CLOCK_MACH_ABSOLUTE_TIME,
                at_most.min(A_WHILE) * 1_000_000,
            )
        };
        return;
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
}

#[cfg(not(target_os = "linux"))]
fn wake(word: &AtomicU64) {
    #[cfg(target_os = "macos")]
    if let Some((_, wake)) = address::calls() {
        // SAFETY: as in `wait`; waking reads nothing but the address. One that nobody waits on answers so, which is
        // no fault.
        unsafe { wake(word.as_ptr().cast(), 8, libc::OS_SYNC_WAKE_BY_ADDRESS_SHARED) };
    }
    let _ = word;
}
