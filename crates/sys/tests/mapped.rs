//! The data file read through a map (`crates/sys/src/mapped.rs`): what another open grows it with is read, what
//! another cuts off is answered as past the end and not a fault that ends the process, and a fault anywhere but the
//! copy is the system's as it was, a stack that overflows included.

#![cfg(all(unix, target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64")))]

use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;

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

/// Nothing, but in the child [`child`] starts: a read through the map, which puts the handler in place, and then
/// a fault of the kind it is told.
#[test]
fn the_child() {
    let (Ok(how), Some(dir)) = (std::env::var(CHILD), std::env::var_os(DIR)) else { return };
    let dir = PathBuf::from(dir);
    let (_directory, mut one) = data(&dir);
    one.grow(4096).expect("it grows");
    assert_eq!(page(&one, 0), Ok(vec![0; 4096]));
    match how.as_str() {
        "unreadable" => {
            // SAFETY: the system chooses the address of a private, anonymous page no one may read.
            let none = unsafe {
                libc::mmap(std::ptr::null_mut(), 1 << 16, libc::PROT_NONE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0)
            };
            // SAFETY: none: reading the page faults, which is the point, and the process is ended by it.
            let read = unsafe { std::ptr::read_volatile(none.cast::<u8>()) };
            eprintln!("read {read} where nothing may be read");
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

/// A stack that overflows, in a process whose handler is in place, is the standard library's to say, and ends the
/// process as it does.
#[test]
fn a_stack_that_overflows_is_said_as_the_standard_library_says_it() {
    let output = child("overflow");
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("has overflowed its stack"), "{said}");
    assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{said}");
}
