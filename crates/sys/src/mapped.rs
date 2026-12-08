//! The data file read through a map (`docs/design.md`, Reads; `docs/plan.md`, Decisions, the read path): each page
//! copied out of a shared, read-only map of the file as `pread` copies one, so that nothing holds a reference into
//! the map and the store, the tree and the format's readers stay as they are.
//!
//! **One reservation, never remapped.** The file is mapped once, from its first byte, over a range far longer than it
//! is. A shared map of a file may run past its end on Linux and macOS: a page wholly past the end faults, and a page
//! another process writes or the file grows into is seen through the system's one cache of the file. So a read makes
//! no call to the system while it lies within the length last seen, and the map is never changed while it is there.
//! A read at an offset past the reservation is made with `pread`.
//!
//! **One map of a file in a process.** Every open of the data file in a process, each reader's included, reads
//! through the one map of it, found by the device and inode the file is, and the map is let go with the last of
//! them. A file is not given the number of one still mapped, since the map keeps it, so a file put in another's
//! place is mapped apart.
//!
//! **A fault is an error.** A read of the map that fails is a signal and not an error: `SIGBUS` for a page past the end
//! or one the device could not give, `SIGSEGV` for one outside any map. The only instructions that read the map are
//! those of one copy, written in assembly so that where they lie is known ([`copy`]), and a handler for both signals,
//! put in place once, sends a fault at one of them to the copy's way out, which says it failed. A fault anywhere else
//! is not this crate's: the handler does what the handler before it would have, and with none, puts the system's back
//! and raises the signal again, so that it is the system's, a fault or a signal sent by `kill` or `raise` alike. Where
//! the handler before was to ignore the signal, a signal sent is ignored and the handler stays, on Linux, where its
//! code tells it from a fault; a fault, and on other systems a signal sent too, has that put back and the handler
//! returns, so that a fault comes again and is the system's, and a signal sent there leaves this crate's handler gone,
//! and a fault of the copy after it ends the process. The handler runs on the signal stack if the thread has one, as
//! the standard library's stack overflow handler, which it may pass a fault to, needs. A handler passed a fault is
//! called as this one runs, with this one's mask, and what the flags it was given with say of how it is called,
//! `SA_RESETHAND` and `SA_NODEFER`, is not done. It is written for handlers that send a fault on or end the process, as
//! the standard library's and a host runtime's do, which ask for neither.

#![cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]

use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::fs::File;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

/// The error a read of the map that faulted with the file long enough is told as: the system's for a failed read.
pub(crate) const FAULTED: i32 = libc::EIO;

/// The most of the file a map covers: a terabyte, or less if the system will not reserve that much.
const MOST: usize = 1 << 40;
/// The least a map is worth reserving; with less, every read is made with `pread`.
const LEAST: usize = 1 << 30;

// The name a symbol of this crate's assembly has: with a leading underscore where the system's C names have one.
#[cfg(target_vendor = "apple")]
macro_rules! symbol {
    ($name:literal) => {
        concat!("_", $name)
    };
}
#[cfg(not(target_vendor = "apple"))]
macro_rules! symbol {
    ($name:literal) => {
        $name
    };
}

// Kept to this object: `.private_extern` on macOS and `.hidden` elsewhere, so that two copies of the crate in one
// process each keep their own.
#[cfg(target_vendor = "apple")]
macro_rules! local {
    ($name:literal) => {
        concat!(".private_extern ", symbol!($name), "\n")
    };
}
#[cfg(not(target_vendor = "apple"))]
macro_rules! local {
    ($name:literal) => {
        concat!(".hidden ", symbol!($name), "\n")
    };
}

// `hardwood_map_copy(into, from, len)` copies `len` bytes and answers 0. Every instruction from its first to
// `hardwood_map_copy_end` may read the map; a fault at one goes to `hardwood_map_copy_failed`, which answers 1. Neither
// touches the stack, so the way out returns as the copy would have.
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    concat!(".globl ", symbol!("hardwood_map_copy")),
    local!("hardwood_map_copy"),
    concat!(symbol!("hardwood_map_copy"), ":"),
    "mov rcx, rdx",
    "rep movsb",
    "xor eax, eax",
    "ret",
    concat!(".globl ", symbol!("hardwood_map_copy_end")),
    local!("hardwood_map_copy_end"),
    concat!(symbol!("hardwood_map_copy_end"), ":"),
    concat!(".globl ", symbol!("hardwood_map_copy_failed")),
    local!("hardwood_map_copy_failed"),
    concat!(symbol!("hardwood_map_copy_failed"), ":"),
    "mov eax, 1",
    "ret",
);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    concat!(".globl ", symbol!("hardwood_map_copy")),
    local!("hardwood_map_copy"),
    concat!(symbol!("hardwood_map_copy"), ":"),
    "2:",
    "cmp x2, #32",
    "b.lo 3f",
    "ldp q0, q1, [x1], #32",
    "stp q0, q1, [x0], #32",
    "sub x2, x2, #32",
    "b 2b",
    "3:",
    "cbz x2, 4f",
    "ldrb w3, [x1], #1",
    "strb w3, [x0], #1",
    "sub x2, x2, #1",
    "b 3b",
    "4:",
    "mov x0, #0",
    "ret",
    concat!(".globl ", symbol!("hardwood_map_copy_end")),
    local!("hardwood_map_copy_end"),
    concat!(symbol!("hardwood_map_copy_end"), ":"),
    concat!(".globl ", symbol!("hardwood_map_copy_failed")),
    local!("hardwood_map_copy_failed"),
    concat!(symbol!("hardwood_map_copy_failed"), ":"),
    "mov x0, #1",
    "ret",
);

unsafe extern "C" {
    fn hardwood_map_copy(into: *mut u8, from: *const u8, len: usize) -> usize;
    static hardwood_map_copy_end: u8;
    static hardwood_map_copy_failed: u8;
}

/// Where the copy's instructions begin and end, and where a fault at one of them goes.
fn table() -> (usize, usize, usize) {
    let begins = hardwood_map_copy as *const () as usize;
    // Only the address of each label is taken; neither is read.
    let (ends, failed) = (&raw const hardwood_map_copy_end as usize, &raw const hardwood_map_copy_failed as usize);
    (begins, ends, failed)
}

/// `len` bytes from `from` into `into`, or `Err` if reading `from` faulted, `into` then holding some of them.
///
/// # Safety
///
/// `into` is `len` bytes this thread may write, and `from` is `len` bytes of address space the process holds mapped
/// or reserved, which reading may fault on but which nothing else is to be done to while the copy runs.
unsafe fn copy(into: *mut u8, from: *const u8, len: usize) -> Result<(), ()> {
    handle_faults();
    // SAFETY: as the caller promises; a fault reading `from` ends the copy at its way out, which answers 1.
    if unsafe { hardwood_map_copy(into, from, len) } == 0 { Ok(()) } else { Err(()) }
}

/// What each signal's handler was before this crate's was put in place.
static BEFORE: OnceLock<[libc::sigaction; 2]> = OnceLock::new();
const SIGNALS: [c_int; 2] = [libc::SIGBUS, libc::SIGSEGV];

/// Put the handler in place for both signals, once in the process.
fn handle_faults() {
    BEFORE.get_or_init(|| {
        SIGNALS.map(|signal| {
            // SAFETY: all zeroes is a `sigaction`, which is then filled in; `sa_mask` is emptied by the system call
            // made for it, and the handler is a function with the signature `SA_SIGINFO` calls.
            let mut ours: libc::sigaction = unsafe { std::mem::zeroed() };
            ours.sa_sigaction = on_fault as *const () as libc::sighandler_t;
            ours.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            // SAFETY: `sa_mask` is a valid `sigset_t` the call writes.
            unsafe { libc::sigemptyset(&raw mut ours.sa_mask) };
            // SAFETY: as above, the call only reads `ours` and writes `before`.
            let mut before: libc::sigaction = unsafe { std::mem::zeroed() };
            // SAFETY: both are valid `sigaction`s; the signal is one a handler may be given.
            let done = unsafe { libc::sigaction(signal, &raw const ours, &raw mut before) };
            assert_eq!(done, 0, "the handler for signal {signal} is put in place");
            before
        })
    });
}

/// A fault: at the copy, sent to its way out; anywhere else, as the handler before would have.
extern "C" fn on_fault(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let (begins, ends, failed) = table();
    // SAFETY: the system calls this with a `ucontext_t` for the thread that faulted, which the handler may change, and
    // the program counter is where the thread goes on from when the handler returns.
    let at = unsafe { counter(context.cast()) };
    if (begins..ends).contains(&*at) {
        *at = failed;
        return;
    }
    let Some(before) = BEFORE.get().and_then(|before| SIGNALS.iter().position(|s| *s == signal).map(|n| before[n]))
    else {
        return;
    };
    let handler = before.sa_sigaction;
    if handler == libc::SIG_DFL {
        // The system's again, and the signal raised again, held until the handler returns: then it does what the
        // system does, whether a fault made it, which would come again, or it was sent, which would not.
        // SAFETY: `before` is the `sigaction` the system gave for this signal, and `raise` may be called in a handler.
        unsafe {
            libc::sigaction(signal, &raw const before, std::ptr::null_mut());
            libc::raise(signal);
        }
    } else if handler == libc::SIG_IGN {
        // A signal sent is ignored, and this handler stays: on Linux, where a sent one's code is zero or less
        // (`SI_USER`, `SI_TKILL`, `SI_QUEUE`) and a fault's more.
        #[cfg(target_os = "linux")]
        {
            // SAFETY: the system gives a handler put with `SA_SIGINFO` the signal's information.
            if unsafe { (*info).si_code } <= 0 {
                return;
            }
        }
        // Ignored again: a fault comes again as the handler returns, which the system does not ignore.
        // SAFETY: `before` is the `sigaction` the system gave for this signal.
        unsafe { libc::sigaction(signal, &raw const before, std::ptr::null_mut()) };
    } else if before.sa_flags & libc::SA_SIGINFO != 0 {
        // SAFETY: a handler given with `SA_SIGINFO` takes the signal, its information and the context.
        let handler: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) = unsafe { std::mem::transmute(handler) };
        handler(signal, info, context);
    } else {
        // SAFETY: a handler given without `SA_SIGINFO` takes the signal alone.
        let handler: extern "C" fn(c_int) = unsafe { std::mem::transmute(handler) };
        handler(signal);
    }
}

/// The program counter of the thread `context` is of, which the handler may set.
///
/// # Safety
///
/// `context` is the `ucontext_t` a signal handler was given, and lives while the result is used.
unsafe fn counter<'c>(context: *mut libc::ucontext_t) -> &'c mut usize {
    // SAFETY: as the caller promises; each field is where the system keeps the program counter, a word.
    unsafe {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let at = (&raw mut (*context).uc_mcontext.gregs[libc::REG_RIP as usize]).cast::<usize>();
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let at = (&raw mut (*context).uc_mcontext.pc).cast::<usize>();
        #[cfg(all(target_vendor = "apple", target_arch = "x86_64"))]
        let at = (&raw mut (*(*context).uc_mcontext).__ss.__rip).cast::<usize>();
        #[cfg(all(target_vendor = "apple", target_arch = "aarch64"))]
        let at = (&raw mut (*(*context).uc_mcontext).__ss.__pc).cast::<usize>();
        &mut *at
    }
}

/// Each file mapped in this process, by its device and inode, and those of files no longer mapped let go of as a file
/// is mapped.
static MAPS: Mutex<BTreeMap<(u64, u64), Weak<Mapped>>> = Mutex::new(BTreeMap::new());

/// A file mapped shared and read-only from its first byte, over a range far longer than it is.
#[derive(Debug)]
pub(crate) struct Mapped {
    at: *mut u8,
    len: usize,
}

// SAFETY: the map is only ever read, and only by `copy`, which any thread may make; it is unmapped when dropped.
unsafe impl Send for Mapped {}
// SAFETY: as for `Send`.
unsafe impl Sync for Mapped {}

impl Mapped {
    /// The map of `file` this process has, or one made of it over [`MOST`] bytes, or the most the system will give
    /// of at least [`LEAST`]; none if it gives less.
    pub(crate) fn of(file: &File) -> Option<Arc<Mapped>> {
        let metadata = file.metadata().ok()?;
        let mut maps = MAPS.lock().unwrap_or_else(PoisonError::into_inner);
        let maps = &mut *maps;
        if let Some(map) = maps.get(&(metadata.dev(), metadata.ino())).and_then(Weak::upgrade) {
            return Some(map);
        }
        maps.retain(|_, map| map.strong_count() > 0);
        let map = Arc::new(Mapped::reserve(file, MOST, LEAST)?);
        maps.insert((metadata.dev(), metadata.ino()), Arc::downgrade(&map));
        Some(map)
    }

    /// `file` mapped over `most` bytes, or the most the system will give, halving each time, of at least `least`;
    /// none if it gives less.
    pub(crate) fn reserve(file: &File, most: usize, least: usize) -> Option<Mapped> {
        let mut len = most;
        while len >= least {
            // SAFETY: the system chooses the address; the descriptor is open for the call, and a shared map outlives
            // it; a map that fails is not used.
            let at = unsafe {
                libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0)
            };
            if at != libc::MAP_FAILED {
                return Some(Mapped { at: at.cast(), len });
            }
            len /= 2;
        }
        None
    }

    /// Whether the map covers `len` bytes at `at`.
    pub(crate) fn covers(&self, at: u64, len: usize) -> bool {
        usize::try_from(at).ok().and_then(|at| at.checked_add(len)).is_some_and(|end| end <= self.len)
    }

    /// The bytes at `at`, which the map covers ([`Mapped::covers`]), copied into `into`: `Err` if reading them
    /// faulted, `into` then holding some of them.
    pub(crate) fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), ()> {
        assert!(self.covers(at, into.len()), "{} bytes at {at} are past the map of {}", into.len(), self.len);
        let at = usize::try_from(at).expect("it is within the map");
        // SAFETY: `into` is this thread's to write; the bytes at `at` lie within the map, which lives as long as
        // `self` and is never changed, and reading them may fault, which `copy` turns into `Err`.
        unsafe { copy(into.as_mut_ptr(), self.at.add(at), into.len()) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: the range is the map `of` made, and nothing reaches it after: it is read only through `self`.
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A copy of memory that is there copies it, and one of memory that is not answers that it faulted, whatever
    /// signal the fault is; the process goes on.
    #[test]
    fn a_copy_that_faults_says_so() {
        let from = vec![7_u8; 100];
        let mut into = vec![0_u8; 100];
        // SAFETY: both are 100 bytes of this thread's.
        assert_eq!(unsafe { copy(into.as_mut_ptr(), from.as_ptr(), 100) }, Ok(()));
        assert_eq!(into, from);
        // A page reserved and never readable.
        // SAFETY: the system chooses the address of a private, anonymous page no one may read.
        let none = unsafe {
            libc::mmap(std::ptr::null_mut(), 1 << 16, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
        };
        assert_ne!(none, libc::MAP_FAILED);
        // SAFETY: `into` is this thread's; the page is reserved and reading it faults, which is what is asked.
        assert_eq!(unsafe { copy(into.as_mut_ptr(), none.cast(), 100) }, Err(()));
        // SAFETY: the page is the one mapped above.
        unsafe { libc::munmap(none, 1 << 16) };
    }

    /// A file of its own under the system's temporary directory, `len` bytes long, open to read.
    fn made(name: &str, len: u64) -> (std::path::PathBuf, File) {
        let path = std::env::temp_dir().join(format!("hardwood-reserve-{name}-{}", std::process::id()));
        File::create(&path).and_then(|file| file.set_len(len)).expect("it is made");
        let file = File::open(&path).expect("it opens");
        (path, file)
    }

    /// A reservation the system will not make is halved until it will, and is none once it is less than the least
    /// asked: no system gives a process 2^62 bytes of addresses, and every one gives it a gibibyte.
    #[test]
    fn a_reservation_refused_is_halved_down_to_the_least() {
        let (path, file) = made("halved", 4096);
        let map = Mapped::reserve(&file, 1 << 62, 1 << 30).expect("some is given");
        assert!(map.len < 1 << 62 && map.len >= 1 << 30, "{}", map.len);
        assert!(map.len.is_power_of_two(), "{}", map.len);
        assert!(Mapped::reserve(&file, 1 << 62, 1 << 61).is_none());
        assert!(Mapped::reserve(&file, 1 << 20, 1 << 21).is_none());
        drop(map);
        let _ = std::fs::remove_file(path);
    }

    /// Every open of a file in a process reads through one map of it, and a file of its own through another, which
    /// mapping leaves the first as it was.
    #[test]
    fn every_open_of_a_file_shares_one_map() {
        let (one, file) = made("shared", 4096);
        let (other, apart) = made("apart", 4096);
        let maps: Vec<_> =
            (0..64).map(|_| Mapped::of(&File::open(&one).expect("it opens")).expect("it is mapped")).collect();
        let first = Mapped::of(&file).expect("it is mapped");
        assert!(maps.iter().all(|map| Arc::ptr_eq(map, &first)));
        // As much as the system gives, which a system of fewer addresses, or a process held to fewer, halves.
        assert!((LEAST..=MOST).contains(&first.len), "{}", first.len);
        assert!(!Arc::ptr_eq(&first, &Mapped::of(&apart).expect("it is mapped")));
        assert!(Arc::ptr_eq(&first, &Mapped::of(&File::open(&one).expect("it opens")).expect("it is mapped")));
        drop((maps, first));
        let _ = (std::fs::remove_file(one), std::fs::remove_file(other));
    }

    /// A file no open maps any more is let go of as another is mapped: what the process keeps of files it mapped
    /// does not grow with each it has.
    #[test]
    fn a_file_no_longer_mapped_is_let_go_of() {
        let (one, file) = made("let-go", 4096);
        let (other, apart) = made("mapped-after", 4096);
        let metadata = file.metadata().expect("it is there");
        drop(Mapped::of(&file).expect("it is mapped"));
        // Another test may map a file between, and let go of it first.
        let after = Mapped::of(&apart).expect("it is mapped");
        let kept = MAPS.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&(metadata.dev(), metadata.ino()));
        assert!(!kept, "let go of once another is mapped");
        drop((after, file, apart));
        let _ = (std::fs::remove_file(one), std::fs::remove_file(other));
    }

    /// A map let go of gives back what it reserved: more reservations made and let go of, one after another, than
    /// the 2^48 bytes of addresses a process has on any system this is built for would hold at once, are each made.
    #[test]
    fn a_map_let_go_of_gives_back_its_addresses() {
        let (path, file) = made("given-back", 4096);
        let len = Mapped::reserve(&file, MOST, LEAST).expect("it is mapped").len;
        for n in 0..=(1_usize << 48) / len {
            assert!(Mapped::reserve(&file, len, len).is_some(), "reservation {n} of {len} bytes");
        }
        drop(file);
        let _ = std::fs::remove_file(path);
    }

    /// Which test this process is to run as a child, if it is one.
    #[cfg(target_os = "linux")]
    const HELD: &str = "HARDWOOD_MAPPED_HELD";

    /// A process the system gives less than a gibibyte more of addresses maps nothing, and reads every file with
    /// `pread`: run as a child of its own, held to half a gibibyte more than it has.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_given_less_than_the_least_maps_nothing() {
        const NAME: &str = "mapped::tests::a_process_given_less_than_the_least_maps_nothing";
        if std::env::var_os(HELD).is_some() {
            let status = std::fs::read_to_string("/proc/self/status").expect("it is read");
            let has = status
                .lines()
                .find_map(|line| line.strip_prefix("VmSize:"))
                .and_then(|kib| kib.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .expect("the size of its addresses")
                << 10;
            let limit = libc::rlimit { rlim_cur: has + (512 << 20), rlim_max: has + (512 << 20) };
            // SAFETY: a valid `rlimit`, which the call only reads.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_AS, &raw const limit) }, 0);
            let (path, file) = made("held", 4096);
            let map = Mapped::of(&file);
            let _ = std::fs::remove_file(path);
            assert!(map.is_none(), "{:?} bytes mapped", map.map(|map| map.len));
            return;
        }
        let this = std::env::current_exe().expect("it is known");
        let output = std::process::Command::new(this)
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env(HELD, "1")
            .output()
            .expect("it runs and is waited for");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stdout));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"), "the child ran it");
    }
}
