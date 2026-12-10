//! A file lock belongs to the open that took it, and is released when its process dies.
//!
//! The design has one lock a file and gives each to whichever open took it, so that two opens of the same file in
//! one process are held apart like two processes, and so that a process that is killed leaves nothing held. POSIX
//! record locks do neither: they belong to the process, and closing any descriptor of the file drops them.
//!
//! More that the design says of these locks is here. A process that is killed leaves nothing held even when a
//! child it started lives on, because a file is opened close-on-exec; and on Unix a child that did inherit the
//! descriptor keeps the lock, which is why. A lock can be held shared, by any number of opens, and is then refused
//! to one that asks for it exclusively; and one held exclusively is refused to one that asks for it shared, which
//! is how a process is asked whether it is there.
//!
//! And a lock is let go by unlocking it. Closing the file is not enough on Unix: a child the process is starting
//! holds a copy of every open from its start until it replaces itself, close-on-exec or not, and the lock is the
//! open's. The tests of one file run as threads of one process and start children, so each of them unlocks what it
//! holds before it closes it, as the kernel will; the last probe here is what shows the difference.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use hardwood_probes::{try_lock, try_lock_shared, unlock};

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

/// Let go of the lock an open holds, and then of the open.
fn let_go(file: File) {
    unlock(&file).expect("the lock is let go");
}

/// Another process that has taken the lock, and what it says and hears.
struct Holder {
    process: Child,
    says: BufReader<ChildStdout>,
    /// What it is sent; `None` once it is hung up on.
    hears: Option<ChildStdin>,
}

/// A holder a check did not kill, because the check failed first, is killed and waited for as the check unwinds,
/// and not left holding its lock on the runner. A child it started reads what the check sent it, and ends once
/// that is closed with the rest.
impl Drop for Holder {
    fn drop(&mut self) {
        if matches!(self.process.try_wait(), Ok(None)) {
            let _ = self.process.kill();
        }
        let _ = self.process.wait();
    }
}

impl Holder {
    /// Start the helper as `command` on the file at `path`, and wait until it says it holds the lock.
    fn start(command: &[&str], path: &Path) -> Holder {
        Holder::start_until(command, path, "held")
    }

    /// Close what it is sent: a helper that reads it ends at its end, and so does a child it started.
    fn hang_up(&mut self) {
        drop(self.hears.take());
    }

    /// Start the helper as `command` on the file at `path`, and wait until it says `ready`.
    fn start_until(command: &[&str], path: &Path, ready: &str) -> Holder {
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
        let mut holder = Holder { process, says, hears: Some(hears) };
        assert_eq!(holder.said(), ready);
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
        self.answers() == "here"
    }

    /// What it, or a child with its input and output, says to a line.
    fn answers(&mut self) -> String {
        let hears = self.hears.as_mut().expect("it is not hung up on");
        writeln!(hears, "are you there").and_then(|()| hears.flush()).expect("it is sent a line");
        self.said()
    }

    /// Whether it is still running.
    fn lives(&mut self) -> bool {
        self.process.try_wait().expect("it is asked after").is_none()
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
/// and has it once the first lets it go.
fn a_second_open_in_the_process_is_refused(name: &str) {
    let path = file(name);
    let (first, second) = (open(&path), open(&path));
    assert!(asked(try_lock(&first)), "nothing holds the lock yet");
    assert!(!asked(try_lock(&second)), "a second open in the same process took the lock");
    // A POSIX record lock is dropped when any descriptor of the file is closed. This one is not.
    drop(open(&path));
    assert!(!asked(try_lock(&second)), "closing another open of the file dropped the lock");
    let_go(first);
    assert!(asked(try_lock(&second)), "the lock was held after the open that took it let it go");
    unlock(&second).expect("the lock is let go");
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
    holder.hang_up();
    given(&ours, Instant::now());
}

/// The lock held shared: by any number of opens at once, in this process and another; refused exclusively while
/// one of them holds it; and given exclusively once the last has let it go or been killed. And held exclusively:
/// refused to one that asks for it shared, until its holder is killed.
fn a_shared_lock_is_held_by_many_and_keeps_out_an_exclusive_one(name: &str) {
    let path = file(name);
    let (first, second, asker) = (open(&path), open(&path), open(&path));
    assert!(asked(try_lock_shared(&first)), "nothing holds the lock yet");
    assert!(asked(try_lock_shared(&second)), "a second open was refused a lock the first holds shared");
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while two opens held it shared");
    let_go(first);
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while an open held it shared");
    let_go(second);
    assert!(asked(try_lock(&asker)), "the lock was refused with no open holding it");
    assert!(!asked(try_lock_shared(&open(&path))), "the lock was shared while an open held it exclusively");
    let_go(asker);

    // And between processes, which is where a process is asked about.
    let (ours, asker) = (open(&path), open(&path));
    let mut holder = Holder::start(&["share"], &path);
    assert!(asked(try_lock_shared(&ours)), "this process was refused a lock another holds shared");
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while two processes held it shared");
    let_go(ours);
    assert!(!asked(try_lock(&asker)), "the lock was taken exclusively while another process held it shared");
    let killed = holder.kill();
    given(&asker, killed);
    unlock(&asker).expect("the lock is let go");

    // The other way round, which is how a process is asked whether it is there: it holds the lock exclusively, a
    // try for it shared is refused for as long as it lives, and is given once it is killed.
    let mut holder = Holder::start(&["hold"], &path);
    assert!(!asked(try_lock_shared(&asker)), "the lock was shared while another process held it exclusively");
    let killed = holder.kill();
    loop {
        if asked(try_lock_shared(&asker)) {
            break;
        }
        assert!(
            killed.elapsed() < Duration::from_secs(30),
            "the lock was still held 30 seconds after its process died"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    unlock(&asker).expect("the lock is let go");
}

/// A lock that is unlocked is free at once, whatever children the process is starting. How many of `ROUNDS` locks
/// that were closed and not unlocked were still held straight after.
///
/// Another thread starts children for as long as this runs. Each round two opens hold the lock shared, both let it
/// go, and a third asks for it exclusively at once.
fn an_unlocked_lock_is_free_at_once_while_children_are_started(name: &str) -> usize {
    use std::sync::atomic::{AtomicBool, Ordering};
    const ROUNDS: usize = 400;

    /// Sets the flag the starting thread waits on as the rounds end, finished or panicked: a round that fails would
    /// otherwise leave the scope joining a thread that starts children for ever.
    struct Over<'a>(&'a AtomicBool);
    impl Drop for Over<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    /// Far longer than the rounds take, which is written to the run's log each time: 0.36 s on Linux, 0.48 s on
    /// macOS and 0.29 s on Windows (CI, 2026-12-09). A thread still starting children past it was never told they
    /// were over. Rounds that pass but take a tenth of it, about 125 times the slowest seen, fail as well, so a
    /// slow climb is seen long before the deadline is what ends it.
    const LONGEST: Duration = Duration::from_secs(600);

    let path = file(name);
    let done = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let began = Instant::now();
            while !done.load(Ordering::Relaxed) {
                assert!(
                    began.elapsed() < LONGEST,
                    "children were started for {LONGEST:?} and the rounds were not over"
                );
                let started = Command::new(env!("CARGO_BIN_EXE_hardwood-probe")).arg("nothing").status();
                assert!(started.expect("a child is started").success());
            }
        });
        let _over = Over(&done);
        let rounds_began = Instant::now();
        let round = |unlocked: bool| {
            let (first, second, asker) = (open(&path), open(&path), open(&path));
            assert!(asked(try_lock_shared(&first)) && asked(try_lock_shared(&second)));
            // Held for about as long as a child takes to start, so that one is often started meanwhile. Spun, not
            // slept: a sleep this short is not one every system gives.
            let held_since = Instant::now();
            while held_since.elapsed() < Duration::from_micros(300) {
                std::hint::spin_loop();
            }
            if unlocked {
                unlock(&first).expect("the lock is let go");
                unlock(&second).expect("the lock is let go");
            }
            drop((first, second));
            let free = asked(try_lock(&asker));
            // The asker's own lock, or after a while the one a child still holds, is gone before the next round.
            if !free {
                given(&asker, Instant::now());
            }
            unlock(&asker).expect("the lock is let go");
            free
        };
        for _ in 0..ROUNDS {
            assert!(round(true), "a lock that was unlocked was still held");
        }
        let held = (0..ROUNDS).filter(|_| !round(false)).count();
        let took = rounds_began.elapsed();
        writeln!(std::io::stderr(), "the rounds took {took:?} while children were started, against {LONGEST:?}")
            .expect("what was seen is written");
        assert!(took < LONGEST / 10, "the rounds took {took:?}, more than a tenth of {LONGEST:?}");
        held
    })
}

/// What was seen of closing without unlocking, where a run's log shows it. Nothing fails on it: how often a child
/// is caught between its start and its replacing itself is the machine's business.
fn observed_of_closing(claim: &str, held: usize) {
    let line = format!(
        "observed {claim}: of 400 locks closed and not unlocked while children were started, {held} were still held straight after"
    );
    writeln!(std::io::stderr(), "{line}").expect("what was seen is written");
}

/// What a process's own lock file has to survive: being removed, by an opener that found its owner gone, while
/// other processes still have it open, mapped or locked. What was seen that the system does not promise.
///
/// One process holds the file locked and another has it mapped and closed. The file is removed. On Unix that
/// always works and the name is gone at once; Windows is asked and what it does is given back, since the design
/// treats removing as tidying and is safe whether or not it happens.
struct Removal {
    /// Removing was refused while a process had the file mapped.
    refused_while_mapped: Option<String>,
    /// Once removed, the name could not be opened.
    name_gone_at_once: bool,
}

fn a_lock_file_is_removed_under_processes_that_have_it_open(name: &str) -> Removal {
    let path = file(name);
    std::fs::write(&path, [7]).expect("the file is written");
    let mut mapper = Holder::start_until(&["map"], &path, "mapped");
    let mut holder = Holder::start(&["hold"], &path);

    let mut refused_while_mapped = None;
    if let Err(error) = std::fs::remove_file(&path) {
        if cfg!(unix) {
            panic!("a file was not removed while another process had it open: {error}");
        }
        refused_while_mapped = Some(error.to_string());
        // The map still gives the file, and so does the name.
        assert_eq!(mapper.answers(), "7");
        assert!(open(&path).metadata().is_ok());
        // With the map gone, and the file still open and locked by the other process, it is removed.
        mapper.hang_up();
        mapper.process.wait().expect("the mapping process ends");
        std::fs::remove_file(&path).expect("the file is removed while another process has it open and locked");
        mapper = Holder::start_until(&["linger"], &path, "lingering");
    } else {
        // The process that mapped it goes on reading it.
        assert_eq!(mapper.answers(), "7");
    }
    let name_gone_at_once = std::fs::File::open(&path).is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
    // The process that holds it locked is none the worse.
    assert!(holder.lives() && mapper.lives());
    holder.kill();
    Removal { refused_while_mapped, name_gone_at_once }
}

// holds: os.lock-file-removed.linux
#[cfg(target_os = "linux")]
#[test]
fn a_file_is_removed_under_processes_that_have_it_open_mapped_and_locked() {
    let removal = a_lock_file_is_removed_under_processes_that_have_it_open("lock-file-removed");
    assert!(removal.refused_while_mapped.is_none() && removal.name_gone_at_once);
}

// holds: os.lock-file-removed.macos
#[cfg(target_os = "macos")]
#[test]
fn a_file_is_removed_under_processes_that_have_it_open_mapped_and_locked() {
    let removal = a_lock_file_is_removed_under_processes_that_have_it_open("lock-file-removed");
    assert!(removal.refused_while_mapped.is_none() && removal.name_gone_at_once);
}

// holds: os.lock-file-removed.windows
#[cfg(windows)]
#[test]
fn a_file_is_removed_under_a_process_that_has_it_open_and_locked() {
    let removal = a_lock_file_is_removed_under_processes_that_have_it_open("lock-file-removed");
    let seen = format!(
        "observed os.lock-file-removed.windows: removed while another process had it mapped: {}; its name gone at once: {}",
        removal.refused_while_mapped.map_or("yes".to_string(), |error| format!("no ({error})")),
        if removal.name_gone_at_once { "yes" } else { "no" },
    );
    writeln!(std::io::stderr(), "{seen}").expect("what was seen is written");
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

// holds: os.lock-unlock.linux
#[cfg(target_os = "linux")]
#[test]
fn an_open_file_description_lock_is_free_as_soon_as_it_is_unlocked() {
    let held = an_unlocked_lock_is_free_at_once_while_children_are_started("lock-unlocked");
    observed_of_closing("os.lock-unlock.linux", held);
}

// holds: os.lock-unlock.macos
#[cfg(target_os = "macos")]
#[test]
fn a_flock_lock_is_free_as_soon_as_it_is_unlocked() {
    let held = an_unlocked_lock_is_free_at_once_while_children_are_started("lock-unlocked");
    observed_of_closing("os.lock-unlock.macos", held);
}

// holds: os.lock-unlock.windows
#[cfg(windows)]
#[test]
fn a_lockfileex_lock_is_free_as_soon_as_it_is_unlocked() {
    let held = an_unlocked_lock_is_free_at_once_while_children_are_started("lock-unlocked");
    observed_of_closing("os.lock-unlock.windows", held);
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
