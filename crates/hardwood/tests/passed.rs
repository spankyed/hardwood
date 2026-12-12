//! The door's count of the sync lock given up on, reached by a holder that makes no progress: another process takes
//! the sync lock and holds it past the give-up, as one stopped under it would, and the opener that waits for its
//! commit to be durable passes it (`docs/design.md`, Group sync). The count a reading sums is then one, not none:
//! the door's `Db::sync_lock_passed` answers what the kernel counted.
//!
//! The holder is this test binary run again, told by its environment which directory's lock to hold: a process of
//! its own, since a lock is held by a process, and no signal is sent to anything.
//!
//! The holder opens the directory with `Directory::open` and takes nothing but the sync lock. Its own file keeps the
//! name it is made under, `own-<number>.new`, which only its own lock's first taking changes and which no process's
//! list of the others reads: the parent's `Db` does not see it as a process there, attached or gone. Its open tidies
//! gone processes' files, and leaves the parent's, whose lock the parent holds. Nothing in the test depends on the
//! holder being seen, only on its holding the sync lock.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hardwood::{Db, Durability};
use hardwood_kernel::system::{How, Lock, System};
use hardwood_sys::Directory;

/// Where the holder is told which directory's sync lock to hold.
const HOLD: &str = "HARDWOOD_TEST_HOLD_THE_SYNC_LOCK";

/// How long the holder holds the lock: past the kernel's give-up of a second, with room for a slow machine.
const HELD: Duration = Duration::from_secs(4);

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-passed-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// In the holder: take the sync lock of the directory named, say so, and hold it for [`HELD`].
fn hold(dir: &Path) {
    let mut directory = Directory::open(dir).expect("the holder opens the directory");
    assert_eq!(directory.lock(Lock::Sync, How::Exclusive, false), Ok(true), "the holder takes the sync lock");
    let mut out = std::io::stdout();
    writeln!(out, "held").expect("the holder says so");
    out.flush().expect("the holder says so");
    std::thread::sleep(HELD);
}

/// An opener whose commit waits behind a holder of the sync lock that makes no progress passes it once, syncs its
/// commit without the lock, and the door counts that once.
#[test]
fn a_holder_of_the_sync_lock_that_makes_no_progress_is_passed_and_counted_once() {
    if let Some(dir) = std::env::var_os(HOLD) {
        hold(Path::new(&dir));
        return;
    }
    let dir = fresh("held");
    let db = Db::open(&dir).expect("it opens");
    let mut holder = Command::new(std::env::current_exe().expect("the test binary"))
        .args(["--exact", "a_holder_of_the_sync_lock_that_makes_no_progress_is_passed_and_counted_once", "--nocapture"])
        .env(HOLD, &dir)
        .stdout(Stdio::piped())
        .spawn()
        .expect("the holder starts");
    let mut said = BufReader::new(holder.stdout.take().expect("the holder's output"));
    let mut line = String::new();
    while !line.contains("held") {
        line.clear();
        assert_ne!(said.read_line(&mut line).expect("the holder's output"), 0, "the holder ended without the lock");
    }

    let (_, commit) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    let began = Instant::now();
    assert_eq!(db.wait_durable(commit.seq), Ok(Durability::Durable));
    let waited = began.elapsed();
    assert_eq!(db.sync_lock_passed(), 1, "the holder was passed once, after {waited:?}");
    assert!(waited < HELD, "the commit was made durable before the holder let go, after {waited:?}");

    assert!(holder.wait().expect("the holder ends").success());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
