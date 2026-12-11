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

/// Crafted: a forgotten process's own file that the forget's remove refuses for permission, which a read-only attribute
/// makes it do: sys's remove keeps the attribute, where `std::fs::remove_file` ignores it. windows-latest removes a
/// file another process maps, its name at once, so the refusal a view makes on a file system without that is reached
/// here by the attribute instead (#328, #334). That the remove was refused is said by what follows the forget: the
/// file is renamed out of the listing, which only a refused remove does; a tidy leaves it while it still cannot be
/// removed, and removes it once it can.
#[cfg(windows)]
#[test]
fn a_forgotten_process_s_file_refused_removal_is_renamed_out_of_the_listing_and_tidied_once_it_can_go() {
    let dir = fresh("refused");
    let mut gone = Directory::open(&dir).expect("it is there");
    assert_eq!(gone.lock(Lock::Own, How::Exclusive, false), Ok(true));
    let theirs = gone.me();
    drop(gone);
    let mut opener = Directory::open(&dir).expect("it is there");
    assert_eq!(opener.lock(Lock::Of(theirs), How::Shared, false), Ok(true), "its lock is free");
    let named = dir.join(format!("own-{theirs:016x}"));
    let read_only = |path: &std::path::Path, read_only: bool| {
        let mut permissions = std::fs::metadata(path).expect("it is there").permissions();
        permissions.set_readonly(read_only);
        std::fs::set_permissions(path, permissions).expect("it is set");
    };
    read_only(&named, true);
    opener.forget(theirs).expect("it is forgotten");
    opener.unlock(Lock::Of(theirs)).expect("it is let go");
    assert_eq!(opener.others(), Ok(vec![]), "it is not listed");
    let renamed = dir.join(format!("own-{theirs:016x}.gone"));
    assert!(renamed.exists() && !named.exists(), "it is renamed out of the listing");
    // A tidy while it still cannot be removed leaves it, and the open goes on.
    drop(Directory::open(&dir).expect("it is there"));
    assert!(renamed.exists(), "it is left while it cannot be removed");
    read_only(&renamed, false);
    drop(Directory::open(&dir).expect("it is there"));
    assert!(!renamed.exists(), "it is tidied once it can go");
    drop(opener);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A writer keeps another process's slots for as long as nobody attaches or goes (W4). That process goes and another
/// opener forgets it: its file is not named by `others` from then, for the writer or for anyone, though the writer
/// still has a view of it. On Windows a file with a view cannot be removed, and a forgotten one is given a name
/// `others` does not list, which the next tidy removes once no view is left.
#[test]
fn a_forgotten_process_is_not_listed_though_a_writer_keeps_a_view_of_its_slots() {
    let dir = fresh("forgotten");
    let mut writer = Directory::open(&dir).expect("it is there");
    let mut gone = Directory::open(&dir).expect("it is there");
    let mut opener = Directory::open(&dir).expect("it is there");
    for process in [&mut writer, &mut gone] {
        assert_eq!(process.lock(Lock::Own, How::Exclusive, false), Ok(true));
    }
    let theirs = gone.me();
    gone.slots(theirs, 0, 64).expect("asked").expect("made");
    let kept = writer.slots(theirs, 0, 64).expect("asked").expect("there");
    drop(gone);
    assert_eq!(opener.lock(Lock::Of(theirs), How::Shared, false), Ok(true), "its lock is free");
    opener.forget(theirs).expect("it is forgotten");
    opener.unlock(Lock::Of(theirs)).expect("it is let go");
    assert_eq!(opener.others(), Ok(vec![writer.me()]));
    assert_eq!(writer.others(), Ok(vec![]));
    // The writer, listing again, lets its view go; the next opener's tidy leaves nothing of the forgotten process.
    drop(kept);
    drop(Directory::open(&dir).expect("it is there"));
    let left: Vec<String> = std::fs::read_dir(&dir)
        .expect("listed")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(&format!("{theirs:016x}")))
        .collect();
    assert_eq!(left, Vec::<String>::new(), "nothing of the forgotten process is left");
    drop((writer, opener));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The writer lock and the sync lock are each one holder's at a time, and two opens in one process are two holders
/// (`os.lock-belongs-to-its-open`).
#[test]
fn the_writer_lock_is_one_holder_s_at_a_time() {
    let dir = fresh("writer");
    let (mut one, mut two) = (Directory::open(&dir).expect("there"), Directory::open(&dir).expect("there"));
    for which in [Lock::Writer, Lock::Sync] {
        assert_eq!(one.lock(which, How::Exclusive, false), Ok(true), "{which:?}");
        assert_eq!(two.lock(which, How::Exclusive, false), Ok(false), "{which:?}");
        one.unlock(which).expect("let go");
        assert_eq!(two.lock(which, How::Exclusive, false), Ok(true), "{which:?}");
    }
    // The lock file's memory is one for both, and a wake is heard.
    let (a, b) = (one.shared(8).expect("made"), two.shared(8).expect("there"));
    a.store(3, 9);
    assert_eq!(b.load(3), 9);
    assert_eq!(b.swap(3, 9, 10), Ok(9));
    assert_eq!(a.add(3, 1), 10);
    assert!(matches!(two.shared(9), Err(hardwood_kernel::system::Fault::Words { asked: 9, has: 8 })));
    one.wake(3).expect("it wakes");
    two.wait(3, 0, u64::MAX).expect("it returns at once: the word holds something else");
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
    one.wait(2, 0, u64::MAX).expect("it returns");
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
        one.wait(word, 0, u64::MAX).expect("it returns");
        fastest = fastest.min(began.elapsed());
        woke.join().expect("it woke");
    }
    assert!(fastest < Duration::from_millis(40), "woken, the fastest of five slept {fastest:?}");
    // Given less than its tenth of a second, unwoken, it sleeps that long and not the tenth; given none, not at all.
    let began = Instant::now();
    one.wait(2, 0, 20).expect("it returns");
    let slept = began.elapsed();
    assert!(slept >= Duration::from_millis(15) && slept < Duration::from_millis(70), "given 20 ms it slept {slept:?}");
    let began = Instant::now();
    one.wait(2, 0, 0).expect("it returns");
    assert!(began.elapsed() < Duration::from_millis(5), "given none it slept {:?}", began.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A punch to the file's end is done and one past it refused; a cut to the file's own length is done and one past it
/// refused, the file as it was.
#[test]
fn a_punch_or_a_cut_to_the_end_is_done_and_one_past_it_refused() {
    use hardwood_kernel::system::{Fault, File as _};
    let dir = fresh("ends");
    let mut data = Directory::open(&dir).expect("there").data().expect("it opens");
    data.grow(1 << 16).expect("it grows");
    assert_eq!(data.punch(1 << 15, 1 << 15), Ok(()));
    let past = (1 << 15) + 1;
    assert_eq!(data.punch(1 << 15, past), Err(Fault::PastTheEnd { at: 1 << 15, len: past, file: 1 << 16 }));
    assert_eq!(data.cut(1 << 16), Ok(()));
    assert_eq!(data.cut((1 << 16) + 1), Err(Fault::PastTheEnd { at: (1 << 16) + 1, len: 0, file: 1 << 16 }));
    assert_eq!(data.len(), 1 << 16);
    drop(data);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write within the length an open knows asks the system nothing (hardwood-performance's count: a length asked
/// before every write, 27 for 24 writes a step). Past it, the length is asked again, and a write within what another
/// open grew the file to is done; one past what another cut it to, once the length is asked, as the writer asks it
/// under the lock, is refused.
#[test]
fn a_write_within_the_length_an_open_knows_asks_the_system_nothing() {
    use hardwood_kernel::system::{Fault, File as _};
    let dir = fresh("known");
    let mut directory = Directory::open(&dir).expect("there");
    let mut data = directory.data().expect("it opens");
    data.grow(1 << 16).expect("it grows");
    let asked = data.asked();
    for at in (0..1 << 16).step_by(4096) {
        assert_eq!(data.write(at, &[7; 4096]), Ok(()));
    }
    assert_eq!(data.asked(), asked, "sixteen writes within what it knows");
    assert_eq!(data.write(1 << 16, &[7; 4096]), Err(Fault::PastTheEnd { at: 1 << 16, len: 4096, file: 1 << 16 }));
    assert_eq!(data.asked(), asked + 1, "one past it asks once");
    let mut other = Directory::open(&dir).expect("there").data().expect("it opens");
    other.grow(1 << 17).expect("it grows");
    assert_eq!(data.write(1 << 16, &[8; 4096]), Ok(()), "within what the other grew it to");
    assert_eq!(data.asked(), asked + 2);
    assert_eq!(data.write(1 << 16, &[9; 4096]), Ok(()));
    assert_eq!(data.asked(), asked + 2, "and known from then");
    other.cut(1 << 15).expect("it cuts");
    assert_eq!(data.len(), 1 << 15, "asked, as the writer asks it under the lock");
    assert_eq!(data.write(1 << 15, &[7; 4096]), Err(Fault::PastTheEnd { at: 1 << 15, len: 4096, file: 1 << 15 }));
    assert_eq!(data.len(), 1 << 15, "and nothing written");
    drop((data, other, directory));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A copy out of a file no map covers, a journal's segment, asks the system nothing where it reads whole (W12): the
/// read answers whether the file is long enough. Within what the open knew, and past it into what another open grew
/// the file to, it reads whole and asks nothing; past what another cut it to, it reads short and is answered past
/// the end, the length asked then, once. A read of nothing, and one that ends past where the system reads, ask first
/// as before: the read could not answer them. A build with checks asks first at every copy, the definition, so
/// there each copy asks once more.
#[test]
fn a_copy_that_reads_whole_asks_the_system_nothing() {
    use hardwood_kernel::system::{Fault, File as _};
    let check = u64::from(cfg!(debug_assertions));
    let dir = fresh("copies");
    let mut directory = Directory::open(&dir).expect("there");
    let mut made = directory.segment(1, true).expect("it is made").expect("it is there");
    made.grow(1 << 16).expect("it grows");
    made.write(0, &[7; 1 << 16]).expect("it is written");
    let one = directory.segment(1, false).expect("it opens").expect("it is there");
    let asked = one.asked();
    let mut page = [0; 4096];
    for at in (0..1 << 16).step_by(4096) {
        assert_eq!(one.copy_out(at, &mut page), Ok(()));
        assert_eq!(page, [7; 4096]);
    }
    assert_eq!(one.asked() - asked, 16 * check, "sixteen copies within what it knew");
    made.grow(1 << 17).expect("it grows");
    made.write(1 << 16, &[8; 4096]).expect("it is written");
    let asked = one.asked();
    assert_eq!(one.copy_out(1 << 16, &mut page), Ok(()), "within what the other grew it to");
    assert_eq!((page, one.asked() - asked), ([8; 4096], check));
    made.cut(1 << 15).expect("it cuts");
    let asked = one.asked();
    let past = Fault::PastTheEnd { at: 1 << 15, len: 4096, file: 1 << 15 };
    assert_eq!(one.copy_out(1 << 15, &mut page), Err(past), "past what the other cut it to");
    assert_eq!(one.asked() - asked, 1 + check, "asked once, for the fault");
    let across = (1 << 15) - 100;
    let past = Fault::PastTheEnd { at: across, len: 4096, file: 1 << 15 };
    assert_eq!(one.copy_out(across, &mut page), Err(past), "across the end");
    let asked = one.asked();
    let nothing = Fault::PastTheEnd { at: 1 << 16, len: 0, file: 1 << 15 };
    assert_eq!(one.copy_out(1 << 16, &mut []), Err(nothing), "nothing, past the end");
    assert_eq!(one.copy_out(4096, &mut []), Ok(()), "nothing, within");
    assert_eq!(one.asked() - asked, 2, "each asked first, the read unable to answer it");
    // Far past the end and read without asking first, the farthest ending where `pread` reaches: the system
    // answers it short, and the length is asked for the fault (hardwood-performance, on #408).
    for at in [1 << 40, i64::MAX as u64 - 4096] {
        let asked = one.asked();
        let past = Fault::PastTheEnd { at, len: 4096, file: 1 << 15 };
        assert_eq!(one.copy_out(at, &mut page), Err(past), "far past the end, at {at}");
        assert_eq!(one.asked() - asked, 1 + check, "asked once, for the fault, at {at}");
    }
    for at in [i64::MAX as u64 - 100, u64::MAX - 100] {
        let past = Fault::PastTheEnd { at, len: 4096, file: 1 << 15 };
        assert_eq!(one.copy_out(at, &mut page), Err(past), "past where the system reads, at {at}");
    }
    drop((one, made, directory));
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is not there is answered as nothing, and not as an error: a segment not made, deleting one, another
/// process's own file, whose lock is then free, and forgetting it.
#[test]
fn what_is_not_there_is_answered_as_nothing() {
    let dir = fresh("not-there");
    let mut one = Directory::open(&dir).expect("there");
    assert_eq!(one.segment(7, false).map(|segment| segment.is_none()), Ok(true));
    assert_eq!(one.delete_segment(7), Ok(()));
    assert_eq!(one.lock(Lock::Of(0xdead), How::Shared, false), Ok(true));
    one.unlock(Lock::Of(0xdead)).expect("it is let go");
    assert_eq!(one.forget(0xdead), Ok(()));
    assert!(matches!(one.slots(0xdead, 0, 64), Ok(None)));
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Each word of each block of a process's slots is its own, and not its file's header: written through its own
/// open, every one is read as written through another's, and a block asked of another size is refused by what the
/// header says.
#[test]
fn every_word_of_every_block_of_slots_is_its_own() {
    use hardwood_kernel::system::Fault;
    let dir = fresh("slots");
    let mut one = Directory::open(&dir).expect("there");
    let mut two = Directory::open(&dir).expect("there");
    assert_eq!(one.lock(Lock::Own, How::Exclusive, false), Ok(true));
    let me = one.me();
    let word = |block: u32, at: usize| u64::from(block) * 10 + at as u64 + 1;
    let blocks: Vec<_> = (0..3).map(|block| one.slots(me, block, 4).expect("asked").expect("made")).collect();
    for (block, words) in (0..).zip(&blocks) {
        (0..4).for_each(|at| words.store(at, word(block, at)));
    }
    for block in 0..3 {
        let theirs = two.slots(me, block, 4).expect("asked").expect("there");
        assert_eq!(
            (0..4).map(|at| theirs.load(at)).collect::<Vec<_>>(),
            (0..4).map(|at| word(block, at)).collect::<Vec<_>>()
        );
    }
    assert!(matches!(two.slots(me, 0, 8), Err(Fault::Words { asked: 8, has: 4 })));
    drop((blocks, one, two));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another process's slots file that holds its header and no words yet, saying another size than the one asked, is
/// refused by what the header says, as one with words is.
#[test]
fn slots_of_another_that_hold_only_a_header_saying_another_size_are_refused() {
    use hardwood_kernel::system::Fault;
    let dir = fresh("slots-header");
    let mut one = Directory::open(&dir).expect("there");
    let other = 0xfeed;
    std::fs::write(dir.join(format!("own-{other:016x}")), 8u64.to_le_bytes()).expect("it is written");
    assert!(matches!(one.slots(other, 0, 4), Err(Fault::Words { asked: 4, has: 8 })));
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A process's own lock let go and taken again is held: another asking is refused.
#[test]
fn a_process_s_own_lock_let_go_and_taken_again_is_held() {
    let dir = fresh("own-again");
    let mut one = Directory::open(&dir).expect("there");
    let mut two = Directory::open(&dir).expect("there");
    assert_eq!(one.lock(Lock::Own, How::Exclusive, false), Ok(true));
    one.unlock(Lock::Own).expect("it is let go");
    assert_eq!(one.lock(Lock::Own, How::Exclusive, false), Ok(true));
    assert_eq!(two.lock(Lock::Of(one.me()), How::Shared, false), Ok(false));
    drop((one, two));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The clock goes on, in milliseconds: read a little apart, it has moved by about as much.
#[test]
fn the_clock_goes_on_in_milliseconds() {
    let dir = fresh("clock");
    let one = Directory::open(&dir).expect("there");
    let before = one.now();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let after = one.now();
    assert!(after >= before + 40 && after < before + 10_000, "{before} then {after}");
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A directory says where it is and which process it is, for whoever reads it in a failure.
#[test]
fn a_directory_says_where_and_who_it_is() {
    let dir = fresh("said");
    let mut one = Directory::open(&dir).expect("there");
    let said = format!("{one:?}");
    assert!(said.contains(&format!("{:?}", dir)) && said.contains(&format!("me: {}", one.me())), "{said}");
    let words = format!("{:?}", one.shared(8).expect("made"));
    assert!(words.contains("words: 8"), "{words}");
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Whether this process may open anything, as root may: such a process cannot be refused, and is not asked.
#[cfg(unix)]
fn root() -> bool {
    // SAFETY: the call only answers.
    unsafe { libc::geteuid() == 0 }
}

/// A file of `dir` made with `mode`.
#[cfg(unix)]
fn made_with(dir: &std::path::Path, name: &str, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, [0; 8]).expect("written");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("its mode is set");
}

/// `dir` given `mode`, and back to one that may be written and removed once `then` is done, or has failed.
#[cfg(unix)]
fn with_mode(dir: &std::path::Path, mode: u32, then: impl FnOnce()) {
    use std::os::unix::fs::PermissionsExt;
    struct Back<'d>(&'d std::path::Path);
    impl Drop for Back<'_> {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("its mode is set");
    let _back = Back(dir);
    then();
}

/// What the system refuses is told as its error, and not taken for a file that is not there: a segment, another
/// process's own file and its slots, and a starter's file, each that this process may not open.
#[cfg(unix)]
#[test]
fn what_the_system_refuses_is_told_and_not_taken_for_gone() {
    if root() {
        return;
    }
    let dir = fresh("refused");
    let mut one = Directory::open(&dir).expect("there");
    made_with(&dir, "journal-0000000000000007", 0o000);
    assert!(one.segment(7, false).is_err());
    made_with(&dir, "own-000000000000beef", 0o000);
    assert!(one.lock(Lock::Of(0xbeef), How::Shared, false).is_err());
    assert!(one.slots(0xbeef, 0, 64).is_err());
    made_with(&dir, "own-000000000000cafe.new", 0o000);
    assert!(Directory::open(&dir).is_err(), "a starter's file it cannot open fails the open");
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A directory nothing may be written in makes no process: the open is refused, and does not draw for ever.
#[cfg(unix)]
#[test]
fn no_process_is_made_where_nothing_may_be_written() {
    if root() {
        return;
    }
    let dir = fresh("shut");
    std::fs::create_dir_all(&dir).expect("made");
    with_mode(&dir, 0o555, || assert!(Directory::open(&dir).is_err()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Forgetting a gone process's file that may not be removed yet leaves it for the next opener; one that is a
/// directory, which no process's file is, is refused, on Linux, where removing a directory as a file says so.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_forgotten_yet_is_left_and_a_directory_refused() {
    if root() {
        return;
    }
    let dir = fresh("forgets");
    let mut one = Directory::open(&dir).expect("there");
    std::fs::create_dir(dir.join("own-000000000000f00d")).expect("made");
    if cfg!(target_os = "linux") {
        assert!(one.forget(0xf00d).is_err());
    }
    made_with(&dir, "own-0000000000000abc", 0o644);
    with_mode(&dir, 0o555, || assert_eq!(one.forget(0xabc), Ok(())));
    assert!(dir.join("own-0000000000000abc").exists(), "left for the next opener");
    drop(one);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What an opener tidies by the name of a forgotten process's file that could not be removed, and that is a directory,
/// which no process's file is: on Linux, where removing a directory as a file says so, the open is refused; elsewhere
/// the system refuses it for permission, as it does a file still kept, and it is left and the open goes on.
#[test]
fn a_directory_tidied_by_a_forgotten_file_s_name_is_refused_on_linux_and_left_elsewhere() {
    let dir = fresh("tidies");
    std::fs::create_dir_all(dir.join("own-000000000000f00d.gone")).expect("made");
    let opened = Directory::open(&dir);
    if cfg!(target_os = "linux") {
        assert!(opened.is_err(), "a directory is no process's file");
    } else {
        assert!(opened.is_ok(), "{:?}", opened.err());
        assert!(dir.join("own-000000000000f00d.gone").exists(), "left");
    }
    drop(opened);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A directory opened without sync puts nothing on the medium when it is asked to sync itself: asked once the
/// directory is gone, it answers as though it had, where one that syncs opens the directory to sync it and is refused.
#[cfg(unix)]
#[test]
fn a_directory_opened_without_sync_syncs_nothing() {
    for syncs in [true, false] {
        let dir = fresh(if syncs { "syncs" } else { "syncs-not" });
        let opened = Directory::open(&dir).expect("there");
        let mut system = if syncs { opened } else { opened.without_sync() };
        assert_eq!(system.sync_directory(), Ok(()), "{syncs}: it is there");
        std::fs::remove_dir_all(&dir).expect("it is removed");
        assert_eq!(system.sync_directory().is_ok(), !syncs, "{syncs}: it is gone");
    }
}
