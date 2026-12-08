//! The data file read through a map (`crates/sys/src/mapped.rs`): what another open grows it with is read, what
//! another cuts off is answered as past the end and not a fault that ends the process, and a fault anywhere but the
//! copy, or a signal sent, is the system's as it was, a stack that overflows included, or goes to the handler that was
//! there before for it, of either kind.

#![cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use hardwood_kernel::system::{Fault, File, System};
use hardwood_sys::{Directory, Handle};

/// A directory of its own under the system's temporary one, empty.
fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-mapped-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The data file of the database in `dir`, opened as a process of its own opens it.
fn data(dir: &Path) -> (Directory, Handle) {
    let mut directory = Directory::open(dir).expect("it is there");
    let data = directory.data().expect("it opens");
    (directory, data)
}

fn page(handle: &Handle, at: u64) -> Result<Vec<u8>, Fault> {
    let mut page = vec![0; 4096];
    handle.copy_out(at, &mut page).map(|()| page)
}

/// What another open writes past the end it grows the file to is read through the map of an open that saw the
/// file shorter.
#[test]
fn what_another_open_grows_the_file_with_is_read() {
    let dir = fresh("grown");
    let ((_one, mut one), (_two, mut two)) = (data(&dir), data(&dir));
    one.grow(4 * 4096).expect("it grows");
    one.write(4096, &[1; 4096]).expect("it is written");
    assert_eq!(page(&one, 4096), Ok(vec![1; 4096]));
    two.grow(1 << 20).expect("it grows");
    two.write(200 * 4096, &[9; 4096]).expect("it is written");
    assert_eq!(page(&one, 200 * 4096), Ok(vec![9; 4096]));
    assert_eq!(page(&one, 1 << 20), Err(Fault::PastTheEnd { at: 1 << 20, len: 4096, file: 1 << 20 }));
    drop((one, two));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A page another open cuts off the file, read through the map of an open that saw it there, is past the end, as
/// `pread` says, and not a fault that ends the process; what is left is read as it was.
#[test]
fn what_another_open_cuts_off_is_past_the_end() {
    let dir = fresh("cut");
    let ((_one, mut one), (_two, mut two)) = (data(&dir), data(&dir));
    one.grow(1 << 20).expect("it grows");
    one.write(0, &[5; 4096]).expect("it is written");
    one.write(200 * 4096, &[6; 4096]).expect("it is written");
    assert_eq!(page(&one, 200 * 4096), Ok(vec![6; 4096]));
    two.cut(1 << 16).expect("it is cut");
    assert_eq!(page(&one, 200 * 4096), Err(Fault::PastTheEnd { at: 200 * 4096, len: 4096, file: 1 << 16 }));
    assert_eq!(page(&one, 0), Ok(vec![5; 4096]));
    drop((one, two));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Which fault the child is to make, if this process is the child.
const CHILD: &str = "HARDWOOD_MAPPED_CHILD";

/// Where the child's database is.
const DIR: &str = "HARDWOOD_MAPPED_DIR";

/// This test binary run again as a child that reads through a map of a database of its own and then faults as `how`
/// says; its database removed once it has ended.
fn child(how: &str) -> std::process::Output {
    let dir = fresh(&format!("child-{how}"));
    let this = std::env::current_exe().expect("it is known");
    let output = Command::new(this)
        .args(["--exact", "the_child", "--nocapture", "--test-threads=1"])
        .env(CHILD, how)
        .env(DIR, &dir)
        .output()
        .expect("it runs and is waited for");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!output.status.success(), "{how}: {}", String::from_utf8_lossy(&output.stderr));
    output
}

/// Where the child faults, for a handler of its own to say whether it was told.
static FAULTS_AT: AtomicUsize = AtomicUsize::new(0);

/// What a plain handler of the child's ends it with.
const PLAIN: i32 = 41;
/// What the child's handler given the fault's information ends it with, told where it faulted.
const TOLD: i32 = 42;
/// What a child that went on as it should ends with.
#[cfg(target_os = "linux")]
const WENT_ON: i32 = 44;
/// What the child's handler given the fault's information ends it with, told elsewhere.
const NOT_TOLD: i32 = 43;

extern "C" fn plain(_: libc::c_int) {
    // SAFETY: ending the process is all there is to do, and `_exit` may be called in a handler.
    unsafe { libc::_exit(PLAIN) };
}

extern "C" fn told(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
    // SAFETY: the system gives a handler put with `SA_SIGINFO` the fault's information.
    let at = unsafe { (*info).si_addr() } as usize;
    // SAFETY: as above.
    unsafe { libc::_exit(if at == FAULTS_AT.load(Ordering::Relaxed) { TOLD } else { NOT_TOLD }) };
}

/// `handler` put for both signals a fault is, with `flags`.
fn put(handler: libc::sighandler_t, flags: libc::c_int) {
    put_for(&[libc::SIGBUS, libc::SIGSEGV], handler, flags);
}

/// `handler` put for each of `signals`, with `flags`.
fn put_for(signals: &[libc::c_int], handler: libc::sighandler_t, flags: libc::c_int) {
    for &signal in signals {
        // SAFETY: all zeroes is a `sigaction`, whose mask is then emptied; the handler is of the kind `flags` say.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler;
        action.sa_flags = flags;
        // SAFETY: as above.
        unsafe { libc::sigemptyset(&raw mut action.sa_mask) };
        // SAFETY: a valid `sigaction`, for a signal a handler may be put for.
        assert_eq!(unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) }, 0);
    }
}

/// `signal` sent to this thread with the code `kill` gives it (`SI_USER`), and handled before this returns. `kill`
/// itself sends it to the process, which may handle it on another thread at any time after.
#[cfg(target_os = "linux")]
fn sent_as_kill_sends(signal: libc::c_int) {
    // SAFETY: all zeroes is a `siginfo_t`, whose number and code are then set.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    info.si_signo = signal;
    info.si_code = libc::SI_USER;
    // SAFETY: a valid `siginfo_t`, which the call only reads; a process may send itself any code at or above zero.
    let sent =
        unsafe { libc::syscall(libc::SYS_rt_tgsigqueueinfo, libc::getpid(), libc::gettid(), signal, &raw const info) };
    assert_eq!(sent, 0, "{}", std::io::Error::last_os_error());
}

/// A read of memory no one may read, which faults.
fn read_the_unreadable() {
    // SAFETY: the system chooses the address of a private, anonymous page no one may read.
    let none = unsafe {
        libc::mmap(std::ptr::null_mut(), 1 << 16, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
    };
    assert_ne!(none, libc::MAP_FAILED);
    FAULTS_AT.store(none as usize, Ordering::Relaxed);
    // SAFETY: none: reading the page faults, which is the point, and the process is ended by it.
    let read = unsafe { std::ptr::read_volatile(none.cast::<u8>()) };
    eprintln!("read {read} where nothing may be read");
}

/// Nothing, but in the child [`child`] starts: the handlers it is told put in place, then a read through the map,
/// which puts this crate's in place after them, and then a fault of the kind it is told.
#[test]
fn the_child() {
    let (Ok(how), Some(dir)) = (std::env::var(CHILD), std::env::var_os(DIR)) else { return };
    match how.as_str() {
        "default" => put(libc::SIG_DFL, 0),
        "plain" => put(plain as *const () as libc::sighandler_t, 0),
        "told" => put(told as *const () as libc::sighandler_t, libc::SA_SIGINFO),
        "sent-default" => put(libc::SIG_DFL, 0),
        "sent-plain" => put_for(&[libc::SIGBUS], plain as *const () as libc::sighandler_t, 0),
        "sent-ignored" => put(libc::SIG_IGN, 0),
        _ => {}
    }
    let dir = PathBuf::from(dir);
    let (_directory, mut one) = data(&dir);
    one.grow(4096).expect("it grows");
    assert_eq!(page(&one, 0), Ok(vec![0; 4096]));
    match how.as_str() {
        "unreadable" | "default" | "plain" | "told" => read_the_unreadable(),
        #[cfg(target_os = "linux")]
        "sent-ignored" => {
            // Each code a signal sent has here, `SI_TKILL` by `raise` and `SI_USER` as by `kill`, each sent to this
            // thread and so handled before the call returns, and before the read after it.
            // SAFETY: sending a signal is always allowed; that it is ignored is the point.
            unsafe { libc::raise(libc::SIGBUS) };
            sent_as_kill_sends(libc::SIGBUS);
            let (_other, mut two) = data(&dir);
            one.grow(8192).expect("it grows");
            assert_eq!(page(&one, 4096), Ok(vec![0; 4096]));
            two.cut(4096).expect("it is cut");
            assert_eq!(page(&one, 4096), Err(Fault::PastTheEnd { at: 4096, len: 4096, file: 4096 }));
            std::process::exit(WENT_ON);
        }
        "sent-default" | "sent-plain" => {
            // SAFETY: raising a signal is always allowed; what it does is the point.
            unsafe { libc::raise(libc::SIGBUS) };
            eprintln!("went on past a signal raised");
        }
        "overflow" => {
            fn deeper(n: u64) -> u64 {
                // Never so deep, but the compiler is not to know.
                if std::hint::black_box(n) == u64::MAX {
                    return 0;
                }
                let stack = std::hint::black_box([n; 128]);
                stack[0] + deeper(std::hint::black_box(n + 1))
            }
            eprintln!("{}", deeper(0));
        }
        _ => panic!("no such fault: {how}"),
    }
}

/// A fault reading memory no one may read, in a process whose handler is in place, ends the process by that
/// signal, as it would with none.
#[test]
fn a_fault_elsewhere_ends_the_process_as_the_system_would() {
    let output = child("unreadable");
    let signal = output.status.signal();
    assert!(
        matches!(signal, Some(libc::SIGSEGV | libc::SIGBUS)),
        "{signal:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A fault, in a process whose handler was put in place where the system's was, ends the process by that signal.
#[test]
fn a_fault_where_the_system_s_handler_was_ends_the_process_as_it_would() {
    let output = child("default");
    let signal = output.status.signal();
    assert!(
        matches!(signal, Some(libc::SIGSEGV | libc::SIGBUS)),
        "{signal:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A fault, in a process whose handler was put in place after a plain handler of its own, goes to that handler.
#[test]
fn a_fault_goes_to_a_plain_handler_that_was_there_before() {
    let output = child("plain");
    assert_eq!(output.status.code(), Some(PLAIN), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A fault, in a process whose handler was put in place after one of its own that is given the fault's information,
/// goes to that handler, told where it faulted.
#[test]
fn a_fault_goes_to_a_handler_that_was_there_before_told_what_it_was() {
    let output = child("told");
    assert_eq!(output.status.code(), Some(TOLD), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A signal sent, and not made by a fault, in a process whose handler was put in place where the system's was, ends
/// the process by that signal: it does not come again as a fault does, and is not lost.
#[test]
fn a_signal_sent_where_the_system_s_handler_was_ends_the_process_as_it_would() {
    let output = child("sent-default");
    assert_eq!(output.status.signal(), Some(libc::SIGBUS), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A signal sent, in a process whose handler was put in place after a plain handler of its own for that signal
/// alone, goes to that handler, and not to the one before for the other signal.
#[test]
fn a_signal_sent_goes_to_the_handler_that_was_there_before_for_it() {
    let output = child("sent-plain");
    assert_eq!(output.status.code(), Some(PLAIN), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A signal sent, in a process whose handler was put in place where the signal was ignored, is ignored, and the
/// handler stays: a read through the map that faults after it is answered as past the end. On Linux, where a signal
/// sent is told from a fault.
#[cfg(target_os = "linux")]
#[test]
fn a_signal_sent_that_was_ignored_is_ignored_and_the_handler_stays() {
    let output = child("sent-ignored");
    assert_eq!(output.status.code(), Some(WENT_ON), "{}", String::from_utf8_lossy(&output.stderr));
}

/// A stack that overflows, in a process whose handler is in place, is the standard library's to say, and ends the
/// process as it does.
#[test]
fn a_stack_that_overflows_is_said_as_the_standard_library_says_it() {
    let output = child("overflow");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("has overflowed its stack"), "{said}");
    assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{said}");
}
