//! A file lock belongs to the open that took it, and is released when its process dies.
//!
//! The design has one lock a file and gives each to whichever open took it, so that two opens of the same file in
//! one process are held apart like two processes, and so that a process that is killed leaves nothing held. POSIX
//! record locks do neither: they belong to the process, and closing any descriptor of the file drops them.

use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hardwood_probes::try_lock;

/// A file of this test's own, empty.
fn file(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    File::create(&path).expect("the file is made");
    path
}

fn open(path: &PathBuf) -> File {
    File::options().read(true).write(true).open(path).expect("the file opens")
}

/// A second open of the file in this process is refused the lock, and has it once the first is closed.
fn a_second_open_in_the_process_is_refused(name: &str) {
    let path = file(name);
    let (first, second) = (open(&path), open(&path));
    assert!(try_lock(&first).expect("the lock is asked for"), "nothing holds the lock yet");
    assert!(!try_lock(&second).expect("the lock is asked for"), "a second open in the same process took the lock");
    drop(first);
    assert!(try_lock(&second).expect("the lock is asked for"), "the lock outlived the open that took it");
}

/// A process that holds the lock and is killed leaves it free. How long that took.
fn a_killed_process_releases_its_lock(name: &str) -> Duration {
    let path = file(name);
    let ours = open(&path);
    let mut holder = Command::new(env!("CARGO_BIN_EXE_hardwood-probe"))
        .arg("hold")
        .arg(&path)
        .stdout(Stdio::piped())
        .spawn()
        .expect("the other process starts");
    let mut said = String::new();
    BufReader::new(holder.stdout.take().expect("its output is piped")).read_line(&mut said).expect("it says so");
    assert_eq!(said.trim(), "held");
    assert!(!try_lock(&ours).expect("the lock is asked for"), "the lock was taken while another process held it");

    // `kill` is SIGKILL on Unix and `TerminateProcess` on Windows: the process gets no chance to let go.
    holder.kill().expect("the other process is killed");
    let killed = Instant::now();
    holder.wait().expect("it is waited for");
    loop {
        if try_lock(&ours).expect("the lock is asked for") {
            return killed.elapsed();
        }
        assert!(
            killed.elapsed() < Duration::from_secs(30),
            "the lock was still held 30 seconds after its process died"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

// holds: os.lock-per-open.linux
#[cfg(target_os = "linux")]
#[test]
fn an_open_file_description_lock_belongs_to_its_open_and_dies_with_its_process() {
    a_second_open_in_the_process_is_refused("lock-per-open");
    a_killed_process_releases_its_lock("lock-of-the-killed");
}

// holds: os.lock-per-open.macos
#[cfg(target_os = "macos")]
#[test]
fn a_flock_lock_belongs_to_its_open_and_dies_with_its_process() {
    a_second_open_in_the_process_is_refused("lock-per-open");
    a_killed_process_releases_its_lock("lock-of-the-killed");
}

// holds: os.lock-per-open.windows
#[cfg(windows)]
#[test]
fn a_lockfileex_lock_belongs_to_its_open() {
    a_second_open_in_the_process_is_refused("lock-per-open");
}

/// The time is printed for `records/os.lock-release.windows.md`, which is read from a run of this on Windows.
// holds: os.lock-release.windows
#[cfg(windows)]
#[test]
fn a_lockfileex_lock_is_released_when_its_process_is_killed() {
    let mut longest = Duration::ZERO;
    for round in 0..20 {
        longest = longest.max(a_killed_process_releases_its_lock(&format!("lock-of-the-killed-{round}")));
    }
    // Written straight to the stream, which the test harness does not capture, so that a run's log has the reading.
    use std::io::Write as _;
    let reading =
        format!("reading os.lock-release.windows: released within {longest:?} of the kill, the longest of 20");
    writeln!(std::io::stderr(), "{reading}").expect("the reading is written");
}
