//! The kernel over the real system: a database made in a directory, written and read by more than one hold on it,
//! and opened again. Two holds in one test process are two processes to the system: each has its own number, its
//! own file and its own opens, and the locks are the opens'.

#![cfg(any(unix, windows))]

use std::ops::Bound;
use std::path::PathBuf;

use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{How, Lock, Shared, System};
use hardwood_kernel::tree::At;
use hardwood_sys::Directory;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

/// A directory of its own under the system's temporary one, empty.
fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-sys-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn rows(hold: &mut Hold<Directory>) -> Vec<(Vec<u8>, Vec<u8>)> {
    hold.catch_up().expect("it follows");
    match hold.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Vec::new(),
        rows => rows.expect("it is read"),
    }
}

#[test]
fn a_database_is_made_written_and_opened_again() {
    let dir = fresh("made");
    let mut hold = Hold::make(Directory::open(&dir).expect("it is there"), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut last = None;
    for n in 0..20u8 {
        let (seq, _) = hold.transact(|db| db.put(b"t", &[n], &[n; 300])).expect("it is committed");
        last = Some(seq);
    }
    let last = last.expect("there are commits");
    assert_eq!(hold.sync(), Ok(last));
    assert_eq!(hold.durable(last), Ok(Durability::Durable));
    hold.checkpoint().expect("it is taken");
    let written = rows(&mut hold);
    drop(hold);
    // Nobody has it open: the next opener recovers it, from the checkpoint and the journal after it.
    let mut opened = Hold::open(Directory::open(&dir).expect("it is there"), WHICH, LEAST).expect("it opens");
    assert_eq!(opened.lock_file().committed(), last);
    assert_eq!(rows(&mut opened), written);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_holds_on_one_database_build_on_each_other_and_read_each_other() {
    let dir = fresh("two");
    let mut one = Hold::make(Directory::open(&dir).expect("it is there"), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::open(Directory::open(&dir).expect("it is there"), WHICH, LEAST).expect("it joins");
    // Joined, not recovered: the generation is as the first laid it out.
    assert_eq!(other.lock_file().generation(), one.lock_file().generation());
    one.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    other.transact(|db| db.put(b"t", b"b", b"2")).expect("it is committed");
    let (last, _) = one.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed");
    assert_eq!(other.catch_up(), Ok(last));
    assert_eq!(rows(&mut other), rows(&mut one));
    // A reader in one sees its snapshot while the other commits.
    let mut reader = other.read().expect("it starts");
    one.transact(|db| db.put(b"t", b"d", b"4")).expect("it is committed");
    let snapshot = reader.read(|db| db.scan(At::Newest, b"t", &ALL, false, usize::MAX)).expect("it is read");
    assert_eq!(snapshot.len(), 3);
    drop(reader);
    // A sync by either publishes what its process vouches for.
    assert_eq!(other.sync().map(|seq| seq >= last), Ok(true));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_process_s_own_lock_says_it_is_there_and_its_slots_are_read_by_another() {
    let dir = fresh("own");
    let mut one = Directory::open(&dir).expect("it is there");
    let mut two = Directory::open(&dir).expect("it is there");
    assert_ne!(one.me(), two.me());
    // A process is listed only once it holds its own lock: until then nobody takes its file for a gone one's.
    assert_eq!((one.others(), two.others()), (Ok(vec![]), Ok(vec![])));
    assert_eq!(two.lock(Lock::Own, How::Exclusive, false), Ok(true));
    assert_eq!(one.others(), Ok(vec![two.me()]));
    assert_eq!(one.lock(Lock::Own, How::Exclusive, false), Ok(true));
    // Held, it is refused to another asking shared; let go, it is given.
    assert_eq!(two.lock(Lock::Of(one.me()), How::Shared, false), Ok(false));
    let mine = one.slots(one.me(), 0, 64).expect("asked").expect("made");
    mine.store(5, 42);
    let theirs = two.slots(one.me(), 0, 64).expect("asked").expect("there");
    assert_eq!(theirs.load(5), 42);
    assert!(two.slots(one.me(), 1, 64).expect("asked").is_none(), "a block not made is not there");
    one.unlock(Lock::Own).expect("it is let go");
    assert_eq!(two.lock(Lock::Of(one.me()), How::Shared, false), Ok(true));
    two.forget(one.me()).expect("it is forgotten");
    two.unlock(Lock::Of(one.me())).expect("it is let go");
    assert_eq!(two.others(), Ok(vec![]));
    assert!(two.slots(one.me(), 0, 64).expect("asked").is_none());
    assert_eq!(one.others(), Ok(vec![two.me()]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_writer_lock_is_one_holder_s_at_a_time() {
    let dir = fresh("writer");
    let (mut one, mut two) = (Directory::open(&dir).expect("there"), Directory::open(&dir).expect("there"));
    assert_eq!(one.lock(Lock::Writer, How::Exclusive, false), Ok(true));
    assert_eq!(two.lock(Lock::Writer, How::Exclusive, false), Ok(false));
    one.unlock(Lock::Writer).expect("let go");
    assert_eq!(two.lock(Lock::Writer, How::Exclusive, false), Ok(true));
    // The lock file's memory is one for both, and a wake is heard.
    let (a, b) = (one.shared(8).expect("made"), two.shared(8).expect("there"));
    a.store(3, 9);
    assert_eq!(b.load(3), 9);
    assert_eq!(b.swap(3, 9, 10), Ok(9));
    assert_eq!(a.add(3, 1), 10);
    assert!(matches!(two.shared(9), Err(hardwood_kernel::system::Fault::Words { asked: 9, has: 8 })));
    one.wake(3).expect("it wakes");
    two.wait(3, 0).expect("it returns at once: the word holds something else");
    let earlier = one.now();
    assert!(two.now() >= earlier, "one clock");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_poisoned_session_is_recovered_with_the_other_attached() {
    let dir = fresh("poison");
    let mut one = Hold::make(Directory::open(&dir).expect("there"), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::open(Directory::open(&dir).expect("there"), WHICH, LEAST).expect("it joins");
    one.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let before = rows(&mut one);
    one.lock_file().poison();
    assert_eq!(other.transact(|db| db.put(b"t", b"b", b"2")).map(|_| ()), Err(Error::Poisoned));
    other.recover().expect("it recovers");
    assert_eq!(rows(&mut other), before);
    assert_eq!(one.transact(|db| db.put(b"t", b"x", b"y")).map(|_| ()), Err(Error::Expired));
    let _ = std::fs::remove_dir_all(&dir);
}

/// An opener that asks whether anybody is there while another process is still starting does not find it, and so
/// does not forget its file: the starter goes on to hold its lock and open.
#[test]
fn a_process_still_starting_is_not_forgotten_by_an_opener_that_asks() {
    let dir = fresh("starting");
    let made = Hold::make(Directory::open(&dir).expect("there"), PAGE, WHICH, LEAST, 1).expect("it is made");
    let starting = Directory::open(&dir).expect("there");
    // Another opener asks, as `Hold::open` does: every process listed, its lock tried shared, forgotten if given.
    let mut asker = Directory::open(&dir).expect("there");
    for other in asker.others().expect("listed") {
        if asker.lock(Lock::Of(other), How::Shared, false).expect("asked") {
            asker.forget(other).expect("forgotten");
            asker.unlock(Lock::Of(other)).expect("let go");
        }
    }
    // The starter joins and reads as any process.
    let mut joined = Hold::open(starting, WHICH, LEAST).expect("it joins");
    assert!(joined.read().is_ok());
    drop((made, joined));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A starter that died before its own lock leaves a file under a name nobody lists; the next opener finds its lock
/// free and removes it. One that is still starting holds that lock, and its file stays.
#[test]
fn a_dead_starter_s_file_is_tidied_and_a_living_one_s_is_not() {
    let dir = fresh("tidy");
    let made = Hold::make(Directory::open(&dir).expect("there"), PAGE, WHICH, LEAST, 1).expect("it is made");
    // A starter that died: its file is there, and nothing holds its lock.
    let dead = dir.join("own-00000000000000aa.new");
    std::fs::write(&dead, b"").expect("written");
    let starting = Directory::open(&dir).expect("there");
    assert!(!dead.exists(), "a dead starter's file is tidied by the next opener");
    // The one still starting is not tidied by another opener, and goes on to join and read.
    let _another = Directory::open(&dir).expect("there");
    let mut joined = Hold::open(starting, WHICH, LEAST).expect("it joins");
    assert!(joined.read().is_ok());
    drop((made, joined));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A wait sleeps on the word until another process changes it and wakes it, and not by looking again every moment:
/// unwoken it sleeps until its timeout, and woken it returns soon after: a futex on Linux, the wait on an address on
/// macOS from 14.4, and a named event on Windows.
#[test]
fn a_wait_sleeps_until_another_process_wakes_it() {
    use std::time::{Duration, Instant};
    let dir = fresh("wake");
    let mut one = Directory::open(&dir).expect("there");
    let _ = one.shared(8).expect("made");
    // Unwoken, it sleeps for as long as a wait is let sleep, a tenth of a second, and not much longer: a wait told
    // its timeout in another unit would sleep for ever or not at all.
    let began = Instant::now();
    one.wait(2, 0).expect("it returns");
    let slept = began.elapsed();
    assert!(slept >= Duration::from_millis(80), "it slept {slept:?}: it looked again, not slept");
    assert!(slept < Duration::from_secs(2), "it slept {slept:?}: past its timeout");
    // Woken by another process once it has changed the word, it returns well before that: at least once of five
    // tries, so that a runner slow for a moment does not fail it.
    let mut fastest = Duration::MAX;
    for word in 3..8 {
        let mut waker = Directory::open(&dir).expect("there");
        let theirs = waker.shared(8).expect("there");
        let woke = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            theirs.store(word, 1);
            waker.wake(word).expect("it wakes");
        });
        let began = Instant::now();
        one.wait(word, 0).expect("it returns");
        fastest = fastest.min(began.elapsed());
        woke.join().expect("it woke");
    }
    assert!(fastest < Duration::from_millis(40), "woken, the fastest of five slept {fastest:?}");
    let _ = std::fs::remove_dir_all(&dir);
}
