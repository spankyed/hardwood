//! A unit the caller holds (`Db::begin`), over the real system in a temporary directory: read at its snapshot,
//! checked at its first write against the commits since, by the journal and by stamps; marks set before and after it
//! writes; refused rather than waiting while another unit of the database writes; and given up when dropped.

#![cfg(any(unix, windows))]

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use hardwood::{Db, Durability, Error, Seq};

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-unit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A database with `t` holding `a` and `b`, in a directory of its own: `name` is the test's, and no two tests give
/// the same, since they run at once in one process and each tidies its directory away.
fn made(name: &str) -> (PathBuf, Db) {
    let dir = fresh(name);
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        tx.put(b"t", b"a", b"1")?;
        tx.put(b"t", b"b", b"1")
    })
    .expect("it is committed");
    (dir, db)
}

fn get(db: &Db, key: &[u8]) -> Option<Vec<u8>> {
    db.read(|snap| snap.get(b"t", key)).expect("read").0
}

/// A unit reads at its snapshot, and writes over a commit since that changed nothing it read; once it writes, it reads
/// its write, which is over the newest commit. (That what it reads before is its snapshot is
/// `a_unit_whose_read_was_changed_is_refused_at_its_first_write`'s, since such a read is one a commit changed.)
#[test]
fn a_unit_reads_its_snapshot_and_then_its_write() {
    let (dir, db) = made("snapshot");
    let mut unit = db.begin().expect("it begins");
    db.write(|tx| tx.put(b"t", b"b", b"2")).expect("another write commits");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
    unit.write(|tx| tx.put(b"t", b"c", b"1")).expect("it writes: it read nothing that changed");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"b")), Ok(Some(b"2".to_vec())), "the newest, under its write");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"c")), Ok(Some(b"1".to_vec())), "what it wrote");
    let committed = unit.commit().expect("it commits");
    assert_eq!(db.committed(), committed.seq);
    assert_eq!(get(&db, b"c"), Some(b"1".to_vec()));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit whose read a commit since its snapshot changed is refused at its first write, and ended: nothing of it is
/// committed. One whose reads no commit changed is not refused for another key's change.
#[test]
fn a_unit_whose_read_was_changed_is_refused_at_its_first_write() {
    let (dir, db) = made("changed");
    let mut changed = db.begin().expect("it begins");
    let mut untouched = db.begin().expect("it begins");
    assert_eq!(untouched.read(|snap| snap.get(b"t", b"b")), Ok(Some(b"1".to_vec())));
    db.write(|tx| tx.put(b"t", b"a", b"2")).expect("another write commits");
    assert_eq!(changed.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())), "its snapshot");
    assert_eq!(changed.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::Changed));
    assert_eq!(changed.read(|snap| snap.get(b"t", b"a")).map(|_| ()), Err(Error::from(hardwood_ended())));
    untouched.write(|tx| tx.put(b"t", b"y", b"1")).expect("what it read is as it was");
    untouched.commit().expect("it commits");
    assert_eq!((get(&db, b"x"), get(&db, b"y")), (None, Some(b"1".to_vec())));
    drop(changed);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a unit that has ended answers.
fn hardwood_ended() -> hardwood_kernel::tree::Error {
    hardwood_kernel::tree::Error::NoWrite
}

/// A key a unit found absent is a read: a commit that puts it refuses the unit.
#[test]
fn a_unit_that_read_a_key_absent_is_refused_once_it_is_put() {
    let (dir, db) = made("absent");
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"new")), Ok(None));
    db.write(|tx| tx.put(b"t", b"new", b"1")).expect("another write commits");
    assert_eq!(unit.write(|tx| tx.put(b"t", b"new", b"2")), Err(Error::Changed));
    assert_eq!(get(&db, b"new"), Some(b"1".to_vec()));
    drop(unit);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 36 MiB of values in a tree of their own, past twice the journal's bound: the journal no longer holds every commit
/// after one made before them.
fn past_the_journal(db: &Db) {
    for n in 0..120u32 {
        db.write(|tx| tx.put(b"big", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
    }
}

/// Once the journal no longer holds every commit since a unit's snapshot, its first write is checked by stamps: one
/// that read a tree no commit since changed writes, and one that read a tree a commit changed is refused.
#[test]
fn past_the_journal_a_unit_s_first_write_is_checked_by_stamps() {
    let (dir, db) = made("stamps");
    db.write(|tx| tx.put(b"u", b"a", b"1")).expect("it is committed");
    let read_at = db.committed();
    let (mut untouched, mut changed) = (db.begin().expect("it begins"), db.begin().expect("it begins"));
    assert_eq!(untouched.read(|snap| snap.get(b"u", b"a")), Ok(Some(b"1".to_vec())));
    assert_eq!(changed.read(|snap| snap.get(b"t", b"b")), Ok(Some(b"1".to_vec())));
    db.write(|tx| tx.put(b"t", b"b", b"2")).expect("another write commits");
    past_the_journal(&db);
    assert_eq!(db.changes(read_at).expect("read"), None, "the journal no longer holds them");
    assert_eq!(changed.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::Changed));
    untouched.write(|tx| tx.put(b"u", b"y", b"1")).expect("the stamps say its tree is as it was");
    untouched.commit().expect("it commits");
    assert_eq!(db.read(|snap| snap.get(b"u", b"y")).expect("read").0, Some(b"1".to_vec()));
    drop(changed);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit that never wrote commits nothing, and answers with the commit it read.
#[test]
fn a_unit_that_never_wrote_commits_nothing() {
    let (dir, db) = made("unit-nothing");
    let before = db.committed();
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.count(b"t")), Ok(2));
    assert_eq!(unit.commit().map(|commit| commit.seq), Ok(before));
    assert_eq!(db.committed(), before);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit that never wrote answers with the commit it read though another has been made since: what it read was of
/// that one, and a read-only step is let out at its number.
#[test]
fn a_unit_that_never_wrote_answers_with_its_snapshot_and_not_the_newest() {
    let (dir, db) = made("never-wrote");
    let read = db.committed();
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
    let since = db.write(|tx| tx.put(b"t", b"x", b"1")).expect("another commits").1.seq;
    assert!(since > read);
    assert_eq!(unit.commit().map(|commit| commit.seq), Ok(read));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write that changes nothing commits nothing: a closure that did nothing answers with the newest commit, and a
/// unit that wrote and rolled back all it did answers with the commit it took the writer at, not its snapshot. The
/// next write takes the number after the last made.
#[test]
fn a_write_that_changes_nothing_commits_nothing() {
    let (dir, db) = made("nothing");
    let newest = db.committed();
    assert_eq!(db.write(|_| Ok::<_, Error>(())).map(|(_, commit)| commit.seq), Ok(newest));
    let mut unit = db.begin().expect("it begins");
    let took = db.write(|tx| tx.put(b"t", b"x", b"1")).expect("another commits").1.seq;
    let mark = unit.savepoint().expect("it is set");
    unit.write(|tx| tx.put(b"t", b"y", b"1")).expect("it writes");
    unit.rollback(mark).expect("all it did is undone");
    assert_eq!(unit.commit().map(|commit| commit.seq), Ok(took));
    assert_eq!(db.committed(), took);
    let next = db.write(|tx| tx.put(b"t", b"z", b"1")).expect("it commits").1.seq;
    assert_eq!(Some(next), took.next(), "no number was taken");
    assert_eq!(get(&db, b"y"), None);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit is refused at its first write by any commit since its snapshot that changed what it read, not only the
/// first of them.
#[test]
fn a_unit_is_refused_by_a_later_commit_since_its_snapshot_and_not_only_the_first() {
    let (dir, db) = made("later");
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
    db.write(|tx| tx.put(b"t", b"b", b"2")).expect("a commit of what it did not read");
    db.write(|tx| tx.put(b"t", b"a", b"2")).expect("a commit of what it read");
    assert_eq!(unit.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::Changed));
    drop(unit);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mark released or rolled back to before a unit writes is taken away, and so is every later one: none of them is
/// a mark at its first write. One never set is no mark, written or not.
#[test]
fn a_mark_taken_away_before_a_unit_writes_is_no_mark_after() {
    let no_such = Err(Error::from(hardwood_kernel::tree::Error::NoSuchMark));
    let (dir, db) = made("taken-away");
    let mut unit = db.begin().expect("it begins");
    assert_eq!((unit.rollback(1), unit.release(3)), (no_such.clone(), no_such.clone()));
    let first = unit.savepoint().expect("it is set");
    unit.release(first).expect("it is taken away");
    let again = unit.savepoint().expect("it is set");
    assert_eq!(again, first, "the number is given again");
    unit.savepoint().expect("it is set");
    unit.rollback(again).expect("it and the one after are taken away");
    assert_eq!(unit.release(again + 1), no_such);
    unit.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    assert_eq!((unit.rollback(first), unit.release(first + 1)), (no_such.clone(), no_such));
    unit.commit().expect("it commits");
    assert_eq!(get(&db, b"x"), Some(b"1".to_vec()));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit that writes while another of the same database holds the writer is refused, and does not wait; so is a
/// closure's write. Once the first ends, either writes.
#[test]
fn a_second_writer_of_a_database_is_refused_while_a_unit_writes() {
    let (dir, db) = made("second");
    let mut first = db.begin().expect("it begins");
    let mut second = db.begin().expect("it begins");
    first.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    assert_eq!(second.write(|tx| tx.put(b"t", b"y", b"1")), Err(Error::WriteOpen));
    assert_eq!(db.write(|tx| tx.put(b"t", b"z", b"1")).map(|_| ()), Err(Error::WriteOpen));
    first.commit().expect("it commits");
    db.write(|tx| tx.put(b"t", b"z", b"1")).expect("a closure's write is made");
    assert_eq!((get(&db, b"x"), get(&db, b"y"), get(&db, b"z")), (Some(b"1".to_vec()), None, Some(b"1".to_vec())));
    drop(second);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit dropped while it writes is given up, and lets the writer go; one aborted is too.
#[test]
fn a_unit_dropped_or_aborted_is_given_up() {
    let (dir, db) = made("dropped");
    let mut dropped = db.begin().expect("it begins");
    dropped.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    drop(dropped);
    let mut aborted = db.begin().expect("it begins");
    aborted.write(|tx| tx.put(b"t", b"y", b"1")).expect("the writer was let go");
    aborted.abort().expect("it is given up");
    db.write(|tx| tx.put(b"t", b"z", b"1")).expect("the writer was let go");
    assert_eq!((get(&db, b"x"), get(&db, b"y"), get(&db, b"z")), (None, None, Some(b"1".to_vec())));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mark set before a unit writes is a mark at its first write: rolled back to, nothing the unit wrote is kept.
/// One set after is the write's own.
#[test]
fn marks_set_before_and_after_a_unit_writes() {
    let (dir, db) = made("marks");
    let mut unit = db.begin().expect("it begins");
    let before = unit.savepoint().expect("it is set");
    unit.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    let after = unit.savepoint().expect("it is set");
    unit.write(|tx| tx.put(b"t", b"y", b"1")).expect("it writes");
    unit.rollback(after).expect("it goes back");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"y")), Ok(None));
    assert_eq!(unit.read(|snap| snap.get(b"t", b"x")), Ok(Some(b"1".to_vec())));
    unit.rollback(before).expect("it goes back");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"x")), Ok(None));
    assert_eq!(unit.rollback(before), Err(Error::from(hardwood_kernel::tree::Error::NoSuchMark)));
    unit.write(|tx| tx.put(b"t", b"z", b"1")).expect("it writes");
    unit.commit().expect("it commits");
    assert_eq!((get(&db, b"x"), get(&db, b"z")), (None, Some(b"1".to_vec())));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A panic while a unit writes, caught, lets the writer go as a panic inside a closure's write does.
#[test]
fn a_panic_while_a_unit_writes_lets_the_writer_go() {
    let (dir, db) = made("panic");
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut unit = db.begin().expect("it begins");
        unit.write(|tx| tx.put(b"t", b"lost", b"x")).expect("it writes");
        panic!("a bug in the caller's");
    }));
    assert!(caught.is_err());
    db.write(|tx| tx.put(b"t", b"after", b"1")).expect("this thread writes again");
    assert_eq!((get(&db, b"lost"), get(&db, b"after")), (None, Some(b"1".to_vec())));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Have a writer in another process look far later, with no lease at all: every snapshot older than the newest commit
/// is expired by it.
fn looked_at_much_later(dir: &std::path::Path) {
    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::readers;
    use hardwood_kernel::system::System;
    let mut outside = hardwood_sys::Directory::open(dir).expect("there");
    let newest = LockFile::new(outside.shared(LockFile::<hardwood_sys::Words>::WORDS).expect("its memory")).committed();
    readers::look(&mut outside, 0, newest, u64::MAX - 1, 0).expect("it looks");
}

/// A unit whose snapshot expires before it writes is refused as expired, at its next read or at its first write,
/// whichever comes first, and is ended: what it read may be of pages used again. The caller begins again.
#[test]
fn a_unit_whose_snapshot_expires_is_refused_at_its_next_read_or_first_write() {
    let (dir, db) = made("expires");
    let expired = Error::Expired;
    for read_next in [true, false] {
        let mut unit = db.begin().expect("it begins");
        assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
        db.write(|tx| tx.put(b"t", b"b", b"2")).expect("another write commits");
        looked_at_much_later(&dir);
        if read_next {
            assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Err(expired.clone()));
            assert_eq!(unit.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::from(hardwood_ended())));
        } else {
            assert_eq!(unit.write(|tx| tx.put(b"t", b"x", b"1")), Err(expired.clone()));
        }
        let mut again = db.begin().expect("it begins again");
        again.write(|tx| tx.put(b"t", b"x", b"2")).expect("it writes");
        again.commit().expect("it commits");
        assert_eq!(get(&db, b"x"), Some(b"2".to_vec()));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit whose session is poisoned before it writes, as a failed sync elsewhere would, is refused as expired at its
/// first write, since the recovery may lose what it read; the next write recovers the session, and is made.
#[test]
fn a_unit_whose_session_is_poisoned_before_it_writes_is_refused_as_expired() {
    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::system::System;
    let (dir, db) = made("poisoned");
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
    let mut other = hardwood_sys::Directory::open(&dir).expect("there");
    LockFile::new(other.shared(LockFile::<hardwood_sys::Words>::WORDS).expect("its memory")).poison();
    assert_eq!(unit.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::Expired));
    db.write(|tx| tx.put(b"t", b"after", b"1")).expect("the session was recovered");
    assert_eq!((get(&db, b"x"), get(&db, b"after")), (None, Some(b"1".to_vec())));
    drop(unit);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A unit whose session another thread recovered before it writes is refused as expired at its first write: the
/// recovery may have lost what it read. The next write attaches again, and is made.
#[test]
fn a_unit_whose_session_was_recovered_before_it_writes_is_refused_as_expired() {
    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::system::System;
    let (dir, db) = made("recovered");
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.get(b"t", b"a")), Ok(Some(b"1".to_vec())));
    let mut other = hardwood_sys::Directory::open(&dir).expect("there");
    LockFile::new(other.shared(LockFile::<hardwood_sys::Words>::WORDS).expect("its memory")).poison();
    let elsewhere = dir.clone();
    std::thread::spawn(move || {
        let db = Db::open(&elsewhere).expect("it opens on another thread");
        db.write(|tx| tx.put(b"t", b"b", b"2")).expect("the session is recovered and written");
    })
    .join()
    .expect("the other thread ends");
    assert_eq!(unit.write(|tx| tx.put(b"t", b"x", b"1")), Err(Error::Expired));
    db.write(|tx| tx.put(b"t", b"after", b"1")).expect("it attaches again");
    assert_eq!((get(&db, b"x"), get(&db, b"b"), get(&db, b"after")), (None, Some(b"2".to_vec()), Some(b"1".to_vec())));
    drop(unit);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Past the journal, a unit that found a tree absent is answered by the tree's name in the catalog: commits that write
/// other trees, whose names lie in other leaves of the catalog, do not refuse it, and one that makes the tree does,
/// whether the unit asked a key of it or only whether it is there.
#[test]
fn past_the_journal_a_unit_that_found_a_tree_absent_is_refused_only_once_it_is_made() {
    let (dir, db) = made("absent-tree");
    // Enough trees, with long names, that the catalog is many leaves, and the name asked lies far from "big".
    db.write(|tx| {
        (0..150u32).try_for_each(|n| tx.put(format!("t{n:03}{}", "-".repeat(90)).as_bytes(), b"k", b"v").map(|_| ()))
    })
    .expect("it is committed");
    let [mut untouched, mut keyed, mut named] = [(); 3].map(|()| db.begin().expect("it begins"));
    for unit in [&mut untouched, &mut keyed] {
        assert_eq!(unit.read(|snap| snap.get(b"zzz absent", b"k")), Ok(None));
    }
    for unit in [&mut untouched, &mut named] {
        assert_eq!(unit.read(|snap| snap.made(b"zzz absent")), Ok(None));
    }
    let read_at = db.committed();
    past_the_journal(&db);
    assert_eq!(db.changes(read_at).expect("read"), None, "the journal no longer holds them");
    untouched.write(|tx| tx.put(b"aa", b"y", b"1")).expect("no commit since wrote its name");
    untouched.commit().expect("it commits");
    db.write(|tx| tx.put(b"zzz absent", b"k", b"made")).expect("it is committed");
    assert_eq!(keyed.write(|tx| tx.put(b"aa", b"z", b"1")), Err(Error::Changed));
    assert_eq!(named.write(|tx| tx.put(b"aa", b"z", b"1")), Err(Error::Changed));
    drop((keyed, named));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write asked what it commits as says the number it commits as, a closure's and a unit's alike; put as a key in
/// big-endian bytes, the numbers order as the commits do.
#[test]
fn a_write_says_the_number_it_commits_as() {
    let (dir, db) = made("seq");
    let (said, committed) = db
        .write(|tx| {
            let seq = tx.seq()?;
            tx.put(b"by", &seq.to_be_bytes(), b"closure")?;
            Ok::<_, Error>(seq)
        })
        .expect("it is committed");
    assert_eq!(said, committed.seq);
    let mut unit = db.begin().expect("it begins");
    let said = unit
        .write(|tx| {
            let seq = tx.seq()?;
            tx.put(b"by", &seq.to_be_bytes(), b"unit")?;
            Ok::<_, Error>(seq)
        })
        .expect("it writes");
    assert_eq!(said, unit.commit().expect("it commits").seq);
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let keys = db.read(|snap| snap.scan(b"by", &all, false, usize::MAX)).expect("read").0;
    let numbers: Vec<_> =
        keys.iter().map(|(key, _)| hardwood::Seq::from_be_bytes(key[..].try_into().expect("8 bytes"))).collect();
    assert!(numbers.is_sorted() && numbers.len() == 2, "{numbers:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot says inside the read the commit it is of, which a read answers with after: a unit's, its snapshot's
/// though a commit came after, and once it writes, the number its write commits as.
#[test]
fn a_snapshot_says_the_commit_it_is_of_inside_the_read() {
    let (dir, db) = made("snap-seq");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let (inside, after) = db.read(|snap| snap.seq()).expect("it reads");
    assert_eq!((inside, after), (first.seq, first.seq));
    let mut unit = db.begin().expect("it begins");
    assert_eq!(unit.read(|snap| snap.seq()), Ok(first.seq));
    let (_, second) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    assert_eq!(unit.read(|snap| snap.seq()), Ok(first.seq), "its snapshot, and not {second:?}");
    let writes = unit.write(|tx| tx.put(b"t", b"c", b"3").and_then(|_| tx.seq())).expect("it writes");
    assert_eq!(unit.read(|snap| snap.seq()), Ok(writes));
    assert_eq!(unit.commit().expect("it commits").seq, writes);
    assert!(writes > second.seq, "{writes:?} after {second:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// While a unit writes, a sync on its thread makes the commit before it durable, under the writer the unit holds; a
/// value staged there is refused, and does not wait on that writer. Once the unit ends, each is had.
#[test]
fn while_a_unit_writes_its_thread_syncs_and_does_not_stage() {
    let (dir, db) = made("holds-off");
    let committed = db.committed();
    assert_eq!(db.durable(committed), Ok(Durability::NotYet));
    let mut unit = db.begin().expect("it begins");
    unit.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    assert_eq!(db.wait_durable(committed), Ok(Durability::Durable));
    assert_eq!(db.durable(committed), Ok(Durability::Durable));
    assert_eq!(db.stage(5000).map(|_| ()), Err(Error::WriteOpen));
    let seq = unit.commit().expect("it commits").seq;
    assert_eq!(db.durable(seq), Ok(Durability::NotYet));
    assert_eq!(db.wait_durable(seq), Ok(Durability::Durable));
    assert!(db.stage(5000).is_ok());
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A sync of another handle, in another thread, is not held off by a unit that writes: it makes what is committed
/// durable while the unit is open, without the writer. It wrote once with everything before durable, so it vouches for
/// every record since; one that cannot is the writer's to append again, and waits for it.
#[test]
fn a_unit_that_writes_does_not_hold_off_another_s_sync() {
    let dir = fresh("another-s-sync");
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.wait_durable(db.committed()), Ok(Durability::Durable));
    let (opened, is_opened) = mpsc::channel();
    let (ask, asked) = mpsc::channel::<Seq>();
    let (answer, answered) = mpsc::channel();
    let other = {
        let dir = dir.clone();
        std::thread::spawn(move || {
            // Opened before the commits it is to make durable, so it vouches for their records.
            let db = Db::open(&dir).expect("it opens again");
            // Under the writer, it learns that no record after the newest commit was written before its own.
            db.write(|tx| tx.put(b"t", b"o", b"1")).expect("it is committed");
            opened.send(()).expect("it is heard");
            let seq = asked.recv().expect("it is asked");
            answer.send(db.wait_durable(seq)).expect("it is heard");
        })
    };
    is_opened.recv().expect("it opened");
    let committed = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed").1.seq;
    let mut unit = db.begin().expect("it begins");
    unit.write(|tx| tx.put(b"t", b"x", b"1")).expect("it writes");
    ask.send(committed).expect("it is heard");
    let synced = answered.recv_timeout(Duration::from_secs(20));
    unit.commit().expect("it commits");
    other.join().expect("it ends");
    assert_eq!(synced, Ok(Ok(Durability::Durable)), "the other's sync did not wait for the unit");
    assert_eq!(db.durable(committed), Ok(Durability::Durable));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
