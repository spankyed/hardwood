//! A file lock belongs to the open that took it, and is released when its process dies.
//!
//! The design has one lock a file and gives each to whichever open took it, so that two opens of the same file in
//! one process are held apart like two processes, and so that a process that is killed leaves nothing held. POSIX
//! record locks do neither: they belong to the process, and closing any descriptor of the file drops them.
//!
//! Three more things the design says of these locks are here. A process that is killed leaves nothing held even
//! when a child it started lives on, because a file is opened close-on-exec; and on Unix a child that did inherit
//! the descriptor keeps the lock, which is why. And a lock can be held shared: the liveness lock is, by every
//! process that has the database open, and whether anyone is alive is asked by trying to take it exclusively.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use hardwood_probes::{try_lock, try_lock_shared};

/// A file of this test's own, empty.
fn file(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    File::create(&path).expect("the file is made");
    path
}

fn open(path: &Path) -> File {
    File::options().read(true).write(true).open(path).expect("the file opens")
}

fn asked(taken: std::io::Result<bool>) -> bool {
    taken.expect("the lock is asked for")
}

/// Another process that has taken the lock, and what it says and hears.
struct Holder {
    process: Child,
    says: BufReader<ChildStdout>,
    hears: ChildStdin,
}

impl Holder {
    /// Start the helper as `command` on the file at `path`, and wait until it says it holds the lock.
    fn start(command: &[&str], path: &Path) -> Holder {
        let mut process = Command::new(env!("CARGO_BIN_EXE_hardwood-probe"))
            .arg(command[0])
            .arg(path)
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the other process starts");
        let says = BufReader::new(process.stdout.take().expect("its output is piped"));
        let hears = process.stdin.take().expect("its input is piped");
        let mut holder = Holder { process, says, hears };
        assert_eq!(holder.said(), "held");
        holder
    }

    /// The next line it, or a child with its output, says.
    fn said(&mut self) -> String {
        let mut said = String::new();
        self.says.read_line(&mut said).expect("it says so");
        said.trim().to_string()
    }

    /// Kill it, and say when. `kill` is SIGKILL on Unix and `TerminateProcess` on Windows: the process gets no
    /// chance to let go.
    fn kill(&mut self) -> Instant {
        self.process.kill().expect("the other process is killed");
        let killed = Instant::now();
        self.process.wait().expect("it is waited for");
        killed
    }

    /// Whether the child it started is alive: a line sent to it is answered.
    fn child_answers(&mut self) -> bool {
        writeln!(self.hears, "are you there").and_then(|()| self.hears.flush()).expect("the child is sent a line");
        self.said() == "here"
    }
}

/// How long after `since` the lock was first given to `ours`.
fn given(ours: &File, since: Instant) -> Duration {
    loop {
        if asked(try_lock(ours)) {
            return since.elapsed();
        }
        assert!(since.elapsed() < Duration::from_secs(30), "the lock was still held 30 seconds after its process died");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A second open of the file in this process is refused the lock, whatever other open of it is closed meanwhile,
/// and has it once the first is closed.
fn a_second_open_in_the_process_is_refused(name: &str) {
    let path = file(name);
    let (first, second) = (open(&path), open(&path));
    assert!(asked(try_lock(&first)), "nothing holds the lock yet");
    assert!(!asked(try_lock(&second)), "a second open in the same process took the lock");
    // A POSIX record lock is dropped when any descriptor of the file is closed. This one is not.
    drop(open(&path));
    assert!(!asked(try_lock(&second)), "closing another open of the file dropped the lock");
    drop(first);
    assert!(asked(try_lock(&second)), "the lock outlived the open that took it");
}

/// A process that holds the lock and is killed leaves it free. How long that took.
fn a_killed_process_releases_its_lock(name: &str) -> Duration {
    let path = file(name);
    let ours = open(&path);
    let mut holder = Holder::start(&["hold"], &path);
    assert!(!asked(try_lock(&ours)), "the lock was taken while another process held it");
    let killed = holder.kill();
    given(&ours, killed)
}

/// A process that holds the lock, starts a child and is killed leaves the lock free while the child lives on.
fn a_child_that_outlives_the_holder_does_not_keep_its_lock(name: &str) {
    let path = file(name);
    let ours = open(&path);
    let mut holder = Holder::start(&["hold-with-child"], &path);
    assert_eq!(holder.said(), "lingering");
    assert!(!asked(try_lock(&ours)), "the lock was taken while another process held it");
    let killed = holder.kill();
    given(&ours, killed);
    assert!(holder.child_answers(), "the child was gone, so the lock being free shows nothing");
}

/// What close-on-exec is for: a child that inherited the descriptor keeps the lock after the holder is killed,
/// for as long as it lives.
#[cfg(unix)]
fn a_child_that_inherited_the_descriptor_keeps_the_lock(name: &str) {
    let path = file(name);
    let ours = open(&path);
    let mut holder = Holder::start(&["hold-with-child", "--inherited"], &path);
    assert_eq!(holder.said(), "lingering");
    holder.kill();
    assert!(!asked(try_lock(&ours)), "the lock was free though a child had inherited the open that took it");
    assert!(holder.child_answers());
    assert!(!asked(try_lock(&ours)));
    // The child ends when nothing more can be sent to it, and the lock with it.
    let Holder { hears, .. } = holder;
    drop(hears);
    given(&ours, Instant::now());
}

/// The lock held shared: by any number of opens at once, in this process and another; refused exclusively while
/// one of them holds it; and given exclusively once the last is closed or killed.
fn a_shared_lock_is_held_by_many_and_keeps_out_an_exclusive_one(name: &str) {
    let path = file(name);
    let (first, second, asker) = (open(&path), open(&path), open(&path));
    assert!(asked(try_lock_shared(&first)), "nothing holds the lock yet");
    assert!(asked(try_lock_shared(&second)), "a second open was refused a lock the first holds shared");
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while two opens held it shared");
    drop(first);
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while an open held it shared");
    drop(second);
    assert!(asked(try_lock(&asker)), "the lock was refused with no open holding it");
    assert!(!asked(try_lock_shared(&open(&path))), "the lock was shared while an open held it exclusively");
    drop(asker);

    // And between processes, which is where the liveness lock is asked about.
    let (ours, asker) = (open(&path), open(&path));
    let mut holder = Holder::start(&["share"], &path);
    assert!(asked(try_lock_shared(&ours)), "this process was refused a lock another holds shared");
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while two processes held it shared");
    drop(ours);
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while another process held it shared");
    let killed = holder.kill();
    given(&asker, killed);
}

// holds: os.lock-per-open.linux
#[cfg(target_os = "linux")]
#[test]
fn an_open_file_description_lock_belongs_to_its_open_and_dies_with_its_process() {
    a_second_open_in_the_process_is_refused("lock-per-open");
    a_killed_process_releases_its_lock("lock-of-the-killed");
    a_child_that_outlives_the_holder_does_not_keep_its_lock("lock-of-the-killed-parent");
    a_child_that_inherited_the_descriptor_keeps_the_lock("lock-inherited");
}

// holds: os.lock-per-open.macos
#[cfg(target_os = "macos")]
#[test]
fn a_flock_lock_belongs_to_its_open_and_dies_with_its_process() {
    a_second_open_in_the_process_is_refused("lock-per-open");
    a_killed_process_releases_its_lock("lock-of-the-killed");
    a_child_that_outlives_the_holder_does_not_keep_its_lock("lock-of-the-killed-parent");
    a_child_that_inherited_the_descriptor_keeps_the_lock("lock-inherited");
}

// holds: os.lock-per-open.windows
#[cfg(windows)]
#[test]
fn a_lockfileex_lock_belongs_to_its_open_and_not_to_a_child_of_its_process() {
    a_second_open_in_the_process_is_refused("lock-per-open");
    a_child_that_outlives_the_holder_does_not_keep_its_lock("lock-of-the-killed-parent");
}

// holds: os.lock-shared.linux
#[cfg(target_os = "linux")]
#[test]
fn an_open_file_description_lock_is_held_shared_by_many_and_keeps_out_an_exclusive_one() {
    a_shared_lock_is_held_by_many_and_keeps_out_an_exclusive_one("lock-shared");
}

// holds: os.lock-shared.macos
#[cfg(target_os = "macos")]
#[test]
fn a_flock_lock_is_held_shared_by_many_and_keeps_out_an_exclusive_one() {
    a_shared_lock_is_held_by_many_and_keeps_out_an_exclusive_one("lock-shared");
}

// holds: os.lock-shared.windows
#[cfg(windows)]
#[test]
fn a_lockfileex_lock_is_held_shared_by_many_and_keeps_out_an_exclusive_one() {
    a_shared_lock_is_held_by_many_and_keeps_out_an_exclusive_one("lock-shared");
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
    let reading =
        format!("reading os.lock-release.windows: released within {longest:?} of the kill, the longest of 20");
    writeln!(std::io::stderr(), "{reading}").expect("the reading is written");
}
