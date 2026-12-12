//! The door over the real system, in a temporary directory: a step's nested units, the output gate, a count and an
//! offset, two openers hearing each other's commits, and a database opened again.

#![cfg(any(unix, windows))]

use std::collections::BTreeMap;
use std::ops::{Bound, ControlFlow};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use hardwood::{Db, Durability, Error, Seq};

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-door-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Why a unit of a step failed, as a caller's own error.
#[derive(Debug, PartialEq)]
enum Failed {
    Door(Error),
    Refused,
}

impl From<Error> for Failed {
    fn from(error: Error) -> Failed {
        Failed::Door(error)
    }
}

#[test]
fn a_step_of_three_nested_units_is_one_write_and_a_failed_unit_is_undone() {
    let dir = fresh("step");
    let db = Db::open(&dir).expect("it opens");
    let ((), commit) = db
        .write(|tx| {
            tx.put(b"step", b"began", b"1")?;
            tx.unit(|tx| {
                tx.put(b"step", b"handler", b"1")?;
                // The repository command fails: what it did is undone, and the handler goes on.
                let refused = tx.unit(|tx| {
                    tx.put(b"step", b"command", b"1")?;
                    Err::<(), _>(Failed::Refused)
                });
                assert_eq!(refused, Err(Failed::Refused));
                assert_eq!(tx.get(b"step", b"command"), Ok(None));
                Ok::<_, Failed>(())
            })?;
            Ok::<_, Failed>(())
        })
        .expect("it is committed");
    let (rows, seq) =
        db.read(|snap| snap.scan(b"step", &(Bound::Unbounded, Bound::Unbounded), false, 10)).expect("read");
    assert_eq!(seq, commit.seq);
    let keys: Vec<&[u8]> = rows.iter().map(|(key, _)| key.as_slice()).collect();
    assert_eq!(keys, vec![&b"began"[..], b"handler"]);
    // A step that fails as a whole commits nothing.
    let failed = db.write(|tx| {
        tx.put(b"step", b"never", b"1")?;
        Err::<(), _>(Failed::Refused)
    });
    assert_eq!(failed, Err(Failed::Refused));
    assert_eq!(db.read(|snap| snap.get(b"step", b"never")).map(|(found, _)| found), Ok(None));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_snapshot_read_is_let_out_once_its_commit_is_durable() {
    let dir = fresh("gate");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    let (value, seq) = db.read(|snap| snap.get(b"t", b"k")).expect("read");
    assert_eq!(value, Some(b"v".to_vec()));
    assert_eq!(db.durable(seq), Ok(Durability::NotYet));
    assert_eq!(db.wait_durable(seq), Ok(Durability::Durable));
    assert_eq!(db.durable(seq), Ok(Durability::Durable));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_count_an_offset_and_a_row_at_an_offset_are_each_a_seek() {
    let dir = fresh("count");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        for n in 0..500u32 {
            tx.put(b"t", format!("k{n:04}").as_bytes(), &[1; 40])?;
        }
        Ok::<_, Error>(())
    })
    .expect("it is committed");
    let ((count, rank, row), _) = db
        .read(|snap| {
            let range = (Bound::Included(b"k0100".to_vec()), Bound::Excluded(b"k0200".to_vec()));
            Ok::<_, Error>((snap.count_in(b"t", &range)?, snap.rank(b"t", b"k0250")?, snap.select(b"t", 300)?))
        })
        .expect("read");
    assert_eq!((count, rank), (100, 250));
    assert_eq!(row.map(|(key, _)| key), Some(b"k0300".to_vec()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tree_whose_name_begins_with_a_zero_byte_is_the_kernel_s() {
    let dir = fresh("reserved");
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.write(|tx| tx.put(b"\0epochs", b"k", b"v")).map(|_| ()), Err(Error::Reserved));
    assert_eq!(db.read(|snap| snap.count(b"\0epochs")).map(|_| ()), Err(Error::Reserved));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_database_is_the_same_opened_again_and_after_it_is_let_go() {
    let dir = fresh("again");
    let db = Db::open(&dir).expect("it opens");
    let (_, commit) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    let same = Db::open(&dir).expect("it opens");
    assert_eq!(same.committed(), commit.seq);
    assert_eq!(db.wait_durable(commit.seq), Ok(Durability::Durable));
    drop((db, same));
    let opened = Db::open(&dir).expect("it opens");
    assert_eq!(opened.read(|snap| snap.get(b"t", b"k")).map(|(found, _)| found), Ok(Some(b"v".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A commit said durable before the database was let go is never lost after it is opened again: asked before
/// anything is synced, it is not yet answered, as its epoch is the one before the session's; a wait answers it
/// durable, the sync beginning the session's epoch, with nothing of the caller's written.
#[test]
fn a_commit_durable_before_it_was_let_go_is_durable_opened_again() {
    let dir = fresh("durable-again");
    let db = Db::open(&dir).expect("it opens");
    let (_, commit) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    assert_eq!(db.wait_durable(commit.seq), Ok(Durability::Durable));
    drop(db);
    let opened = Db::open(&dir).expect("it opens");
    assert_eq!(opened.committed(), commit.seq);
    assert_eq!(opened.durable(commit.seq), Ok(Durability::NotYet));
    assert_eq!(opened.wait_durable(commit.seq), Ok(Durability::Durable));
    assert_eq!(opened.durable(commit.seq), Ok(Durability::Durable));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The newest commit of a database opened again, never synced before it was let go, is made durable by waiting for
/// it, before anything is written: what a read-only step read is let out.
#[test]
fn the_newest_commit_opened_again_is_made_durable_by_waiting_before_any_write() {
    let dir = fresh("wait-again");
    let db = Db::open(&dir).expect("it opens");
    let (_, commit) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    drop(db);
    let opened = Db::open(&dir).expect("it opens");
    let (_, seq) = opened.read(|snap| snap.get(b"t", b"k")).expect("read");
    assert_eq!(seq, commit.seq);
    assert_eq!(opened.wait_durable(seq), Ok(Durability::Durable));
    assert_eq!(opened.durable(seq), Ok(Durability::Durable));
    let _ = std::fs::remove_dir_all(&dir);
}

/// So is it by a second opener that joined the first before anything was written.
#[test]
fn the_newest_commit_opened_again_is_made_durable_by_a_second_opener_before_any_write() {
    let dir = fresh("wait-joined");
    let db = Db::open(&dir).expect("it opens");
    let (_, commit) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    drop(db);
    let opened = Db::open(&dir).expect("it opens");
    let joined = std::thread::scope(|scope| {
        let dir = &dir;
        scope.spawn(move || Db::open(dir).expect("it joins").wait_durable(commit.seq)).join().expect("it answers")
    });
    assert_eq!(joined, Ok(Durability::Durable));
    assert_eq!(opened.durable(commit.seq), Ok(Durability::Durable));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Another opener, on a thread of its own as another process would be, hears this one's commit without polling.
#[test]
fn an_opener_hears_another_s_commit() {
    let dir = fresh("hear");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let there = dir.clone();
    let (ready, seen_it) = std::sync::mpsc::channel();
    let listener = std::thread::spawn(move || {
        let db = Db::open(&there).expect("it opens");
        let seen = db.committed();
        ready.send(()).expect("the writer is there");
        let heard = db.wait_for_commit(seen, Duration::MAX).expect("it hears");
        let value = db.read(|snap| snap.get(b"t", b"b")).map(|(found, _)| found);
        (seen, heard, value)
    });
    // The next commit comes after the listener has seen what it waits past.
    seen_it.recv().expect("the listener is there");
    let (_, second) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    let (seen, heard, value) = listener.join().expect("it ran");
    assert_eq!(seen, first.seq);
    assert_eq!(heard, Some(second.seq));
    assert_eq!(value, Ok(Some(b"2".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A wait given a time and no commit after what it waits past says nothing once the time has gone by, and not long
/// after; one with a commit there says it, however little time it was given.
#[test]
fn a_wait_given_a_time_says_nothing_once_it_has_gone_by() {
    let dir = fresh("wait-within");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    for within in [Duration::ZERO, Duration::from_millis(30), Duration::from_millis(250)] {
        let began = Instant::now();
        assert_eq!(db.wait_for_commit(first.seq, within), Ok(None), "{within:?}");
        let took = began.elapsed();
        // A wait of the system's comes back when it is told, and the time is the system's clock's.
        assert!(took >= within && took < within + Duration::from_millis(100), "{within:?}: {took:?}");
    }
    let (_, second) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    assert_eq!(db.wait_for_commit(first.seq, Duration::ZERO), Ok(Some(second.seq)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A wait given a little more than the tenth of a second each system's wait sleeps at most answers none no sooner than
/// it was told, again and again: the kernel's clock is whole milliseconds, read rounded down, and the door gives it one
/// more than is left so that it never finds the time gone by sooner than the door would.
#[test]
fn a_wait_past_the_system_s_tenth_of_a_second_answers_none_no_sooner_than_it_was_told() {
    let dir = fresh("wait-past-a-tenth");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    for extra in 1..=24 {
        let within = Duration::from_millis(100) + Duration::from_micros(extra * 137);
        let began = Instant::now();
        assert_eq!(db.wait_for_commit(first.seq, within), Ok(None));
        let took = began.elapsed();
        assert!(took >= within, "given {within:?} it answered after {took:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A thread blocked in a wait given a time ends within that time of being told its database is closing, though no
/// commit is ever made: it looks up each time the wait answers none, sees it is told, and closes (D1). With no time,
/// the wait would sleep on with nothing to wake it.
#[test]
fn a_thread_blocked_in_a_wait_ends_within_its_time_of_its_database_closing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = fresh("wait-close");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let within = Duration::from_millis(50);
    let closing = Arc::new(AtomicBool::new(false));
    let told = Arc::clone(&closing);
    let there = dir.clone();
    let (ready, waiting) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let db = Db::open(&there).expect("it opens");
        ready.send(()).expect("the closer is there");
        let mut waits = 0_u32;
        while !told.load(Ordering::SeqCst) {
            assert_eq!(db.wait_for_commit(first.seq, within), Ok(None), "no commit is made");
            waits += 1;
        }
        // Taken as the waiting ends, before the close: what is held is the wait's time, and a close's syncs on a busy
        // runner are not (a Windows run read 237 ms with the close in it).
        let ended = Instant::now();
        drop(db);
        (waits, ended)
    });
    waiting.recv().expect("the waiter is there");
    std::thread::sleep(Duration::from_millis(200));
    let told_at = Instant::now();
    closing.store(true, Ordering::SeqCst);
    let (waits, ended) = waiter.join().expect("it ran");
    let took = ended.duration_since(told_at);
    assert!(waits >= 2, "it waited {waits} times in 200 ms of 50 ms waits");
    assert!(took < within + Duration::from_millis(100), "it ended {took:?} after it was told");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A count, an offset and the row at an offset each read as many pages as the tree is high, or fewer, however many
/// rows it has; a scan reads every page it passes.
#[test]
fn a_seek_reads_a_few_pages_and_a_walk_reads_them_all() {
    let dir = fresh("seek");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        for n in 0..20_000u32 {
            tx.put(b"t", format!("k{n:06}").as_bytes(), &[7; 40])?;
        }
        Ok::<_, Error>(())
    })
    .expect("it is committed");
    let ((seeks, walk), _) = db
        .read(|snap| {
            let mut seeks = Vec::new();
            let range = (Bound::Included(b"k005000".to_vec()), Bound::Excluded(b"k015000".to_vec()));
            assert_eq!(snap.count_in(b"t", &range)?, 10_000);
            seeks.push(snap.pages_read());
            assert_eq!(snap.rank(b"t", b"k012345")?, 12_345);
            seeks.push(snap.pages_read());
            assert_eq!(snap.select(b"t", 17_000)?.map(|(key, _)| key), Some(b"k017000".to_vec()));
            seeks.push(snap.pages_read());
            let before = snap.pages_read();
            assert_eq!(snap.scan(b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX)?.len(), 20_000);
            Ok::<_, Error>((seeks, snap.pages_read() - before))
        })
        .expect("read");
    // Each seek reads a path from the root to a leaf, at each end of a range: a handful of pages, not hundreds.
    let each: Vec<u64> = seeks.iter().scan(0, |was, now| Some(now - std::mem::replace(was, *now))).collect();
    assert!(each.iter().all(|pages| *pages <= 8), "{each:?} pages read by a count, a rank and a select");
    assert!(walk > 100, "a scan of 20,000 rows read {walk} pages");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A kept read is let alone by a writer whose look comes after any lease has run out, where a read is expired by it:
/// a commit is made while each reads, and then a writer in another process looks, far later and with no lease at all.
#[test]
fn a_kept_read_is_not_expired_however_long_it_is_held() {
    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::readers;
    use hardwood_kernel::system::System;
    let dir = fresh("kept");
    let db = Db::open(&dir).expect("it opens");
    let other = Db::open(&dir).expect("it opens again");
    for kept in [false, true] {
        db.write(|tx| tx.put(b"t", b"k", b"before")).expect("it is committed");
        let reading = |snap: &mut hardwood::Snap<'_>| {
            assert_eq!(snap.get(b"t", b"k")?, Some(b"before".to_vec()));
            other.write(|tx| tx.put(b"t", b"k", b"after")).expect("it is committed");
            let mut outside = hardwood_sys::Directory::open(&dir).expect("there");
            let newest =
                LockFile::new(outside.shared(LockFile::<hardwood_sys::Words>::WORDS).expect("its memory")).committed();
            readers::look(&mut outside, 0, newest, u64::MAX - 1, 0).expect("it looks");
            snap.get(b"t", b"k")
        };
        let answer = if kept { db.read_kept(reading) } else { db.read(reading) }.map(|(value, _)| value);
        match kept {
            true => assert_eq!(answer, Ok(Some(b"before".to_vec()))),
            false => assert_eq!(answer, Err(Error::Expired)),
        }
    }
    drop((db, other));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write that says it maintains is told so by the commits a watch reads, with every range it changed; one that does
/// not is not. And what a maintainer knows an index by: the commit that made its tree.
#[test]
fn a_write_that_maintains_is_told_so_and_a_tree_is_known_by_its_making() {
    let dir = fresh("maintains");
    let db = Db::open(&dir).expect("it opens");
    let (_, seen) = db.write(|tx| tx.put(b"delta", b"a", b"1")).expect("it is committed");
    let (_, folded) = db
        .write(|tx| {
            tx.delete(b"delta", b"a")?;
            tx.put(b"segments", b"1", b"a")?;
            tx.maintains()
        })
        .expect("it is committed");
    let (_, plain) = db.write(|tx| tx.put(b"delta", b"b", b"2")).expect("it is committed");
    let changes = db.changes(seen.seq).expect("they are read").expect("the journal holds them");
    let told: Vec<_> = changes.iter().map(|(seq, changed)| (*seq, changed.maintains())).collect();
    assert_eq!(told, [(folded.seq, true), (plain.seq, false)]);
    let mut delta = hardwood::Ranges::new();
    delta.key(b"delta", b"a");
    assert!(changes[0].1.meets(&delta));
    // Each tree is known by the commit that made it, in a write and in a snapshot.
    assert_eq!(db.read(|snap| snap.made(b"segments")).map(|(made, _)| made), Ok(Some(folded.seq)));
    let (within, made) = db
        .write(|tx| {
            tx.drop_tree(b"delta")?;
            tx.put(b"delta", b"a", b"1")?;
            Ok::<_, Error>((tx.made(b"delta")?, tx.made(b"none")?))
        })
        .expect("it is committed");
    assert_eq!(within, (Some(made.seq), None));
    assert_eq!(db.read(|snap| snap.made(b"\x00epochs")).map(|(made, _)| made), Err(Error::Reserved));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A snapshot that expires under a read is answered as expired, whatever the caller's closure answered: what it
/// made of pages that may have been used again is not answered.
#[test]
fn a_read_whose_snapshot_expires_is_answered_expired_over_the_caller_s_error() {
    use hardwood_kernel::lockfile::LockFile;
    use hardwood_kernel::system::System;
    let dir = fresh("expired");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    let answer = db.read(|snap| {
        snap.get(b"t", b"k")?;
        // The session is poisoned while the read is under way, as a failed sync elsewhere would.
        let mut other = hardwood_sys::Directory::open(&dir).expect("there");
        let shared = other.shared(LockFile::<hardwood_sys::Words>::WORDS).expect("the lock file's memory");
        LockFile::new(shared).poison();
        Err::<(), _>(Failed::Refused)
    });
    assert_eq!(answer, Err(Failed::Door(Error::Expired)));
    // The next call recovers the session and goes on.
    assert!(db.write(|tx| tx.put(b"t", b"after", b"it")).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A watch is what a read touched and the commit it read: it goes stale when a commit after says it changed what
/// was read, and at no other time.
#[test]
fn a_watch_goes_stale_when_a_commit_changes_what_it_read() {
    let dir = fresh("watch");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        tx.put(b"notes", b"a", b"1")?;
        tx.put(b"notes", b"z", b"9")
    })
    .expect("it is committed");
    let range = (Bound::Included(b"a".to_vec()), Bound::Excluded(b"m".to_vec()));
    let (count, seen, read) = db.read_tracked(|snap| snap.count_in(b"notes", &range)).expect("read");
    assert_eq!(count, 1);
    let stale = |db: &Db| {
        let changes = db.changes(seen).expect("read").expect("the journal holds them");
        changes.iter().any(|(_, changed)| changed.meets(&read))
    };
    db.write(|tx| tx.put(b"notes", b"x", b"8")).expect("it is committed");
    assert!(!stale(&db), "a commit outside what was read");
    db.write(|tx| tx.put(b"notes", b"b", b"2")).expect("it is committed");
    assert!(stale(&db), "a commit inside it");
    // Asked of the stamps instead, as a watch that fell behind the journal would.
    let (changed, _) = db.read(|snap| snap.changed_since(b"notes", &range, seen)).expect("read");
    assert!(changed);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A feed consumer reads the commits after its cursor and keeps its cursor in the commit that holds what it derived:
/// each commit is processed once, however often it reads.
#[test]
fn a_feed_consumer_processes_each_commit_once() {
    let dir = fresh("feed");
    let db = Db::open(&dir).expect("it opens");
    let consume = |db: &Db| {
        let (cursor, _) = db.read(|snap| snap.cursor(b"counter")).expect("read");
        let after = cursor.unwrap_or(Seq::NONE);
        let changes = db.changes(after).expect("read").expect("the journal holds them");
        let Some(last) = changes.last().map(|(seq, _)| *seq) else { return 0 };
        // What it derives: how many notes were changed, in the same commit as its cursor.
        let n = changes.len() as u64;
        db.write(|tx| {
            let had =
                tx.get(b"derived", b"count")?.map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().expect("a count")));
            tx.put(b"derived", b"count", &(had + n).to_le_bytes())?;
            tx.advance(b"counter", cursor, last)
        })
        .expect("it is committed");
        n
    };
    db.write(|tx| tx.put(b"notes", b"a", b"1")).expect("it is committed");
    db.write(|tx| tx.put(b"notes", b"b", b"2")).expect("it is committed");
    // The database's first commit, its epoch's, and the two notes.
    assert_eq!(consume(&db), 3);
    // Its own commit is one it is given next, and only that.
    assert_eq!(consume(&db), 1);
    db.write(|tx| tx.put(b"notes", b"c", b"3")).expect("it is committed");
    assert_eq!(consume(&db), 2, "the new note and its own last commit");
    // What it derived counted each commit once.
    let (count, _) = db.read(|snap| snap.get(b"derived", b"count")).expect("read");
    assert_eq!(count, Some(6_u64.to_le_bytes().to_vec()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A consumer that rebuilds does so in the write that stores its cursor, and puts the cursor at the commit that
/// write read: a commit made by another writer after the consumer last looked is in what it rebuilt, and the cursor
/// names it.
#[test]
fn a_rebuild_in_a_write_names_the_commit_it_read() {
    let dir = fresh("rebuild");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"notes", b"a", b"1")).expect("it is committed");
    let looked = db.committed();
    // Another writer, of its own, commits after the consumer looked and before its write.
    let other = dir.clone();
    let (_, made) = std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| tx.put(b"notes", b"b", b"2")).expect("it is committed")
    })
    .join()
    .expect("it runs");
    assert!(made.seq > looked);
    // The rebuild: every note, read in the write that stores the cursor.
    let ((rebuilt, at), _) = db
        .write(|tx| {
            let notes = tx.scan(b"notes", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX)?.len() as u64;
            tx.put(b"derived", b"count", &notes.to_le_bytes())?;
            let at = tx.reads_from()?;
            tx.advance(b"counter", None, at)?;
            Ok::<_, Error>((notes, at))
        })
        .expect("it is committed");
    assert_eq!(rebuilt, 2, "the other writer's note is in what was rebuilt");
    assert_eq!(at, made.seq, "the cursor names the commit the write read, not the one looked at before it");
    let (cursor, _) = db.read(|snap| snap.cursor(b"counter")).expect("read");
    assert_eq!(cursor, Some(made.seq));
    // From there the consumer is given its own commit and nothing it rebuilt.
    let changes = db.changes(made.seq).expect("read").expect("the journal holds them");
    assert_eq!(changes.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write reads what it has written: a scan, a count, an offset and the row at an offset, as a snapshot has them,
/// of the tree with the write's puts and deletes in it.
#[test]
fn a_write_reads_its_own_writes() {
    let dir = fresh("tx-reads");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        for key in [b"a", b"c", b"e"] {
            tx.put(b"t", key, b"1")?;
        }
        Ok::<_, Error>(())
    })
    .expect("it is committed");
    let all = (Bound::Unbounded, Bound::Unbounded);
    let ((rows, count, before, at, missing), _) = db
        .write(|tx| {
            tx.put(b"t", b"b", b"2")?;
            tx.delete(b"t", b"e")?;
            let rows = tx.scan(b"t", &all, false, usize::MAX)?;
            let count = tx.count_in(b"t", &(Bound::Included(b"b".to_vec()), Bound::Excluded(b"c".to_vec())))?;
            Ok::<_, Error>((rows, count, tx.rank(b"t", b"c")?, tx.select(b"t", 1)?, tx.count(b"none")?))
        })
        .expect("it is committed");
    let keys: Vec<_> = rows.iter().map(|(key, _)| key.clone()).collect();
    assert_eq!(keys, vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    assert_eq!((count, before, missing), (1, 2, 0));
    assert_eq!(at, Some((b"b".to_vec(), b"2".to_vec())));
    // What the write read is what it committed.
    let (read, _) = db.read(|snap| snap.scan(b"t", &all, false, usize::MAX)).expect("read");
    assert_eq!(read, rows);
    let _ = std::fs::remove_dir_all(&dir);
}

/// How many segments of journal the database's directory holds.
fn segments(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .expect("it is there")
        .filter(|entry| entry.as_ref().is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with("journal-")))
        .count()
}

/// A database written through the door is checkpointed once its journal passes the bound (`docs/design.md`,
/// Backpressure), so the journal stays near the bound however much is written; and the commits after one a watch
/// saw long ago are then answered as no longer there, for the stamps to answer instead.
#[test]
fn a_journal_written_through_the_door_is_checkpointed_and_trimmed() {
    let dir = fresh("backpressure");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"first", b"1")).expect("it is committed");
    let mut most = 0;
    // 36 MiB of values, past twice the bound.
    for n in 0..120u32 {
        db.write(|tx| tx.put(b"t", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
        most = most.max(segments(&dir));
    }
    // The bound is 16 MiB, a segment of the door's (W22), and the journal is kept from the checkpoint before the
    // newest: twice the bound at most, and a segment more at each end.
    eprintln!("backpressure: at most {most} segments, {} at the end", segments(&dir));
    assert!(most <= 4, "the journal held {most} segments at most");
    // Each made at the door's size, as long as nothing longer was made before it.
    for entry in std::fs::read_dir(&dir).expect("it is there") {
        let entry = entry.expect("it is listed");
        if entry.file_name().to_string_lossy().starts_with("journal-") {
            let len = entry.metadata().expect("it is there").len();
            assert_eq!(len, hardwood_kernel::journal::SEGMENT, "{:?}", entry.file_name());
        }
    }
    assert_eq!(db.changes(first.seq).expect("read"), None, "the journal no longer holds every commit after it");
    let (changed, _) =
        db.read(|snap| snap.changed_since(b"t", &(Bound::Unbounded, Bound::Unbounded), first.seq)).expect("read");
    assert!(changed, "the stamps answer instead");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A clean close ends in a checkpoint of the newest commit, so that the next open has nothing to replay.
#[test]
fn a_clean_close_ends_in_a_checkpoint() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    let dir = fresh("close");
    let db = Db::open(&dir).expect("it opens");
    let (_, made) = db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    drop(db);
    let bytes = std::fs::read(dir.join("data")).expect("it is there");
    let header =
        hardwood_format::file::Header::from_bytes(&bytes[..hardwood_format::file::Header::BYTES]).expect("whole");
    let hold =
        Hold::open(hardwood_sys::Directory::open(&dir).expect("it opens"), header.database(), LEAST).expect("it opens");
    assert_eq!(hold.lock_file().checkpoints().0, made.seq, "the newest commit is checkpointed");
    drop(hold);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A panic inside a write, caught, gives the write up and lets go of the writer lock: this thread writes again,
/// another opener does, and the database is closed and opened again with what was committed.
#[test]
fn a_panic_inside_a_write_is_caught_and_the_database_goes_on() {
    let dir = fresh("panic");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.write(|tx| -> Result<(), Error> {
            tx.put(b"t", b"lost", b"x")?;
            panic!("a bug in the caller's");
        })
    }));
    assert!(caught.is_err());
    let (read, _) = db.read(|snap| snap.get(b"t", b"lost")).expect("read");
    assert_eq!(read, None, "nothing of it is kept");
    db.write(|tx| tx.put(b"t", b"b", b"2")).expect("this thread writes again");
    let other = dir.clone();
    std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| tx.put(b"t", b"c", b"3")).expect("another opener writes");
    })
    .join()
    .expect("it ran");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    let (count, _) = db.read(|snap| snap.count(b"t")).expect("read");
    assert_eq!(count, 3);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A thread that panics in a write and is not caught drops the database as it unwinds, which takes no checkpoint and
/// does not panic again.
#[test]
fn a_thread_that_panics_in_a_write_closes_its_database_as_it_unwinds() {
    let dir = fresh("unwinding");
    let db = Db::open(&dir).expect("it opens");
    let other = dir.clone();
    let ended = std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
        db.write(|_| -> Result<(), Error> { panic!("a bug in the caller's") }).expect("it panics");
    })
    .join();
    assert!(ended.is_err());
    db.write(|tx| tx.put(b"t", b"b", b"2")).expect("another thread writes");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The newest checkpoint's commit, as a process beside this one finds it.
fn checkpointed(dir: &std::path::Path) -> Seq {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    let bytes = std::fs::read(dir.join("data")).expect("it is there");
    let header =
        hardwood_format::file::Header::from_bytes(&bytes[..hardwood_format::file::Header::BYTES]).expect("whole");
    let directory = hardwood_sys::Directory::open(dir).expect("it opens");
    Hold::join(directory, header.database(), LEAST, 1).expect("it is joined").lock_file().checkpoints().0
}

/// Only a thread that wrote takes a checkpoint as it closes, and not one that is unwinding.
#[test]
fn a_thread_that_only_read_or_that_unwinds_takes_no_checkpoint_as_it_closes() {
    let dir = fresh("closers");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let before = checkpointed(&dir);
    let other = dir.clone();
    std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.read(|snap| snap.get(b"t", b"a")).expect("read");
    })
    .join()
    .expect("it ran");
    assert_eq!(checkpointed(&dir), before, "a thread that only read");
    let other = dir.clone();
    let ended = std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| tx.put(b"t", b"b", b"1")).expect("it is committed");
        let _open = &db;
        panic!("a bug in the caller's");
    })
    .join();
    assert!(ended.is_err());
    assert_eq!(checkpointed(&dir), before, "a thread that unwinds");
    let other = dir.clone();
    let made = std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| tx.put(b"t", b"c", b"1")).expect("it is committed").1.seq
    })
    .join()
    .expect("it ran");
    assert_eq!(checkpointed(&dir), made, "a thread that wrote");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A close does not wait for a writer: while another opener is inside a write, a thread that wrote closes at once.
#[test]
fn a_close_does_not_wait_for_a_writer() {
    use std::sync::mpsc;
    let dir = fresh("closing");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let (inside, is_inside) = mpsc::channel();
    let (closed, is_closed) = mpsc::channel();
    let other = dir.clone();
    let writer = std::thread::spawn(move || {
        let db = Db::open(&other).expect("it opens");
        db.write(|tx| {
            inside.send(()).expect("heard");
            // Until the other has closed, or far longer than a close takes.
            let heard = is_closed.recv_timeout(std::time::Duration::from_secs(20)).is_ok();
            tx.put(b"t", b"b", b"2")?;
            Ok::<_, Error>(heard)
        })
        .expect("it is committed")
        .0
    });
    is_inside.recv().expect("it is inside its write");
    drop(db);
    closed.send(()).expect("heard");
    assert!(writer.join().expect("it ran"), "the close came back while the other was inside its write");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A checkpoint a write was made to take, refused, is not the write's answer: the commit is made, and what it was
/// refused with is there to be asked for, until one is taken.
#[cfg(unix)]
#[test]
fn a_forced_checkpoint_that_fails_is_there_to_be_asked_for() {
    use std::os::unix::fs::PermissionsExt;
    let dir = fresh("refused");
    let allow = |mode: u32| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).expect("set");
    };
    let db = Db::open(&dir).expect("it opens");
    let fill = |db: &Db, round: u8| {
        for n in 0..70u32 {
            db.write(|tx| tx.put(b"t", &[&[round][..], &n.to_be_bytes()].concat(), &[round; 300 << 10]))
                .expect("it is committed");
        }
    };
    fill(&db, 0);
    // Two checkpoints more and there is a segment to delete, which a directory that may not be written refuses.
    let range = (Bound::Unbounded, Bound::Unbounded);
    allow(0o555);
    let stopped_by_nothing = std::fs::write(dir.join("a-file"), b"").is_ok();
    db.write(|tx| tx.delete_range(b"t", &range)).expect("it is committed");
    let mut failed = None;
    for n in 0..4u8 {
        db.write(|tx| tx.put(b"u", &[n], b"v")).expect("the commit is made all the same");
        failed = failed.or(db.checkpoint_failed());
    }
    allow(0o755);
    // A user no permission stops, as a container's may be, can be refused nothing this way.
    assert!(failed.is_some() || stopped_by_nothing, "a checkpoint was refused, and says so");
    fill(&db, 1);
    fill(&db, 2);
    assert_eq!(db.checkpoint_failed(), None, "one was taken since");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The commits after one seen are read though the session is to be recovered, or was and this process expired: the
/// door recovers it, or attaches again, and reads them. A consumer's stored cursor is where it stored it.
#[test]
fn commits_are_read_after_the_session_failed_and_was_recovered() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    for by_another in [false, true] {
        let dir = fresh("mended");
        let db = Db::open(&dir).expect("it opens");
        let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
        db.wait_durable(first.seq).expect("it is durable");
        let bytes = std::fs::read(dir.join("data")).expect("it is there");
        let header =
            hardwood_format::file::Header::from_bytes(&bytes[..hardwood_format::file::Header::BYTES]).expect("whole");
        let directory = hardwood_sys::Directory::open(&dir).expect("it opens");
        let mut other = Hold::join(directory, header.database(), LEAST, 1).expect("it is joined");
        other.lock_file().poison();
        if by_another {
            other.recover().expect("it recovers");
        }
        let changes = db.changes(Seq::NONE).expect("it is mended");
        assert!(changes.is_none_or(|changes| changes.iter().any(|(seq, _)| *seq == first.seq)), "{by_another}");
        db.write(|tx| tx.put(b"t", b"b", b"2")).expect("and writes");
        drop((other, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// An open tells apart what it found in a data file that is not a database it reads: a file not hardwood's, one of a
/// version this build does not read, and one damaged. It makes nothing over any of them.
#[test]
fn an_open_tells_a_file_not_hardwood_s_one_of_another_version_and_one_damaged() {
    use hardwood_format::file::Header;
    use hardwood_format::hash::crc32c;
    let refused = |name: &str, change: &dyn Fn(&mut Vec<u8>)| {
        let dir = fresh(name);
        let db = Db::open(&dir).expect("it opens");
        db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
        drop(db);
        let mut bytes = std::fs::read(dir.join("data")).expect("it is there");
        change(&mut bytes);
        std::fs::write(dir.join("data"), &bytes).expect("it is written");
        let answer = Db::open(&dir).map(|_| ());
        assert_eq!(std::fs::read(dir.join("data")).expect("it is there"), bytes, "{name}: nothing is made over it");
        let _ = std::fs::remove_dir_all(&dir);
        answer
    };
    let not_ours = |bytes: &mut Vec<u8>| bytes.iter_mut().for_each(|byte| *byte = b'x');
    assert_eq!(refused("not-hardwood", &not_ours), Err(Error::NotHardwood));
    let later = |bytes: &mut Vec<u8>| {
        bytes[8..12].copy_from_slice(&(hardwood_format::VERSION + 1).to_le_bytes());
        let checksum = crc32c(0, &bytes[..32]);
        bytes[32..Header::BYTES].copy_from_slice(&checksum.to_le_bytes());
    };
    assert_eq!(refused("later-version", &later), Err(Error::UnknownVersion { version: hardwood_format::VERSION + 1 }));
    let flipped = |bytes: &mut Vec<u8>| bytes[20] ^= 1;
    assert!(matches!(refused("damaged-header", &flipped), Err(Error::Damaged(_))));
    let cut = |bytes: &mut Vec<u8>| bytes.truncate(bytes.len() - 100);
    assert!(matches!(refused("cut-short", &cut), Err(Error::Damaged(_))));
}

/// Whether a commit is durable is a read, which syncs nothing: a process a recovery expired attaches again and is
/// answered, and a session that failed is not recovered by it, a recovery being a sync, so is answered not yet. A wait
/// recovers it, and is answered.
#[test]
fn whether_a_commit_is_durable_is_answered_after_the_session_failed() {
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    for by_another in [false, true] {
        let dir = fresh("durable-mended");
        let db = Db::open(&dir).expect("it opens");
        let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
        assert_eq!(db.wait_durable(first.seq), Ok(Durability::Durable));
        let bytes = std::fs::read(dir.join("data")).expect("it is there");
        let header =
            hardwood_format::file::Header::from_bytes(&bytes[..hardwood_format::file::Header::BYTES]).expect("whole");
        let directory = hardwood_sys::Directory::open(&dir).expect("it opens");
        let mut other = Hold::join(directory, header.database(), LEAST, 1).expect("it is joined");
        other.lock_file().poison();
        if by_another {
            other.recover().expect("it recovers");
        }
        let asked = if by_another { Durability::Durable } else { Durability::NotYet };
        assert_eq!(db.durable(first.seq), Ok(asked), "{by_another}");
        assert_eq!(other.lock_file().generation().poisoned, !by_another, "not recovered by the asking");
        assert_eq!(db.wait_durable(first.seq), Ok(Durability::Durable), "{by_another}");
        drop((other, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// No commit at all, [`Seq::NONE`], is before every commit and durable: on a database just made, where nothing has
/// ended an epoch, and in a later epoch, where an epoch before has.
#[test]
fn no_commit_at_all_is_durable() {
    let dir = fresh("none-durable");
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.durable(Seq::NONE), Ok(Durability::Durable));
    assert_eq!(db.wait_durable(Seq::NONE), Ok(Durability::Durable));
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    assert_eq!(db.wait_durable(first.seq), Ok(Durability::Durable));
    drop(db);
    let db = Db::open(&dir).expect("it opens again, in an epoch of its own");
    let (_, later) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    assert!(later.seq.epoch() > first.seq.epoch(), "{later:?} after {first:?}");
    assert_eq!(db.wait_durable(later.seq), Ok(Durability::Durable));
    assert_eq!(db.durable(Seq::NONE), Ok(Durability::Durable));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A write says which commits are of the history it builds on: those made, this session's and the one's before, and
/// its own; and not one that is not made. One whose caller minds is given up by the caller's own error.
#[test]
fn a_write_says_whether_its_history_holds_a_commit() {
    let dir = fresh("holds");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    let (_, read) = db.read(|snap| snap.get(b"t", b"a")).expect("read");
    let unmade = Seq::new(read.epoch() + 5, 1);
    let held = |seq: Seq| db.write(|tx| tx.holds(seq)).expect("it is asked").0;
    assert_eq!((held(first.seq), held(read), held(unmade)), (true, true, false));
    let given_up = db.write(|tx| {
        tx.put(b"t", b"derived", b"x").map_err(Failed::Door)?;
        if tx.holds(unmade).map_err(Failed::Door)? { Ok(()) } else { Err(Failed::Refused) }
    });
    assert_eq!(given_up.err(), Some(Failed::Refused));
    let (derived, _) = db.read(|snap| snap.get(b"t", b"derived")).expect("read");
    assert_eq!(derived, None);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A consumer's cursor ended is gone from what a snapshot reads, and the journal after it is kept for it no longer;
/// an end from where the cursor is not is refused, and nothing of its write is kept.
#[test]
fn a_cursor_ended_is_kept_for_no_longer() {
    let dir = fresh("cursor-ended");
    let db = Db::open(&dir).expect("it opens");
    let (at, _) = db
        .write(|tx| {
            tx.put(b"t", b"first", b"1")?;
            let at = tx.reads_from()?;
            tx.advance(b"consumer", None, at)?;
            Ok::<_, Error>(at)
        })
        .expect("it is committed");
    let end = |after: Seq| {
        db.write(|tx| {
            tx.put(b"t", b"ended", b"1")?;
            tx.end_cursor(b"consumer", after)
        })
        .map(|_| ())
    };
    let ended =
        || db.read(|snap| Ok::<_, Error>((snap.cursor(b"consumer")?, snap.get(b"t", b"ended")?))).expect("read").0;
    let other = Seq::new(at.epoch(), at.place() + 1);
    assert_eq!(end(other), Err(Error::CursorMoved));
    assert_eq!(ended(), (Some(at), None), "nothing of a refused end is kept");
    assert_eq!(end(at), Ok(()));
    assert_eq!(ended(), (None, Some(b"1".to_vec())));
    assert_eq!(end(at), Err(Error::CursorMoved), "it is ended once");
    for n in 0..120u32 {
        db.write(|tx| tx.put(b"t", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
    }
    assert_eq!(db.changes(at).expect("read"), None);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A consumer is told a refused move from any other failure: its cursor is elsewhere than it read it, or would be at a
/// commit that is not there. Either way nothing of the write is kept, and from the cursor there is it goes on.
#[test]
fn a_refused_move_of_a_cursor_is_told_from_any_other_failure() {
    let dir = fresh("refused-moves");
    let db = Db::open(&dir).expect("it opens");
    let (_, first) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let (_, second) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    let store = |after: Option<Seq>, to: Seq| {
        db.write(|tx| {
            tx.put(b"derived", b"to", format!("{to:?}").as_bytes())?;
            tx.advance(b"consumer", after, to)
        })
        .map(|_| ())
    };
    let stored = || {
        let (cursor, _) = db.read(|snap| snap.cursor(b"consumer")).expect("read");
        let (derived, _) = db.read(|snap| snap.get(b"derived", b"to")).expect("read");
        (cursor, derived)
    };
    let of = |seq: Seq| (Some(seq), Some(format!("{seq:?}").into_bytes()));
    assert_eq!(store(None, first.seq), Ok(()));
    // Another of the same consumer, which read no cursor; and one that remembers another.
    assert_eq!(store(None, second.seq), Err(Error::CursorMoved));
    assert_eq!(store(Some(second.seq), second.seq), Err(Error::CursorMoved));
    let unmade = Seq::new(second.seq.epoch(), second.seq.place() + 1000);
    assert_eq!(store(Some(first.seq), unmade), Err(Error::NotInHistory { seq: unmade }));
    assert_eq!(stored(), of(first.seq), "nothing of a refused write is kept");
    assert_eq!(store(Some(first.seq), second.seq), Ok(()));
    assert_eq!(stored(), of(second.seq));
    let other = db.write(|tx| tx.put(b"\0mine", b"k", b"v")).map(|_| ());
    assert_eq!(other, Err(Error::Reserved), "another failure is another");
    let said = [Error::CursorMoved.to_string(), Error::NotInHistory { seq: unmade }.to_string()];
    assert!(said[0].contains("cursor") && said[1].contains("history"), "{said:?}");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A data file whose header does not read is not a database that is not there: it is another version's, or damaged, and
/// opening it says so and leaves every file as it was.
#[test]
fn a_database_whose_header_does_not_read_is_refused_and_left_as_it_was() {
    let files = |dir: &PathBuf| -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .expect("it is listed")
            .map(|entry| entry.expect("it is there"))
            .map(|entry| entry.file_name().into_string().expect("a name of ours"))
            .filter(|name| name == "data" || name.starts_with("journal-"))
            .map(|name| (name.clone(), std::fs::read(dir.join(&name)).expect("it is read")))
            .collect();
        files.sort();
        files
    };
    for at in [0, 8, 12, 20, 33] {
        let dir = fresh(&format!("header-{at}"));
        let db = Db::open(&dir).expect("it opens");
        db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
        drop(db);
        let mut data = std::fs::read(dir.join("data")).expect("it is read");
        data[at] ^= 1;
        std::fs::write(dir.join("data"), &data).expect("it is written");
        let before = files(&dir);
        let opened = Db::open(&dir).map(|_| ());
        assert!(opened.is_err(), "byte {at}: it opened");
        assert!(files(&dir) == before, "byte {at}: a file is not as it was: {opened:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    // And a data file that is gone, beside a journal with commits in it.
    let dir = fresh("header-gone");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| tx.put(b"t", b"k", b"v")).expect("it is committed");
    drop(db);
    std::fs::remove_file(dir.join("data")).expect("it is removed");
    let before = files(&dir);
    let opened = Db::open(&dir).map(|_| ());
    assert!(opened.is_err(), "it opened");
    let journal =
        |files: Vec<(String, Vec<u8>)>| files.into_iter().filter(|(name, _)| name != "data").collect::<Vec<_>>();
    assert!(journal(files(&dir)) == journal(before), "the journal is not as it was: {opened:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The block a hole is punched in.
const BLOCK: u64 = 4096;

/// The newest journal segment of the database in `dir`.
fn newest_segment(dir: &std::path::Path) -> PathBuf {
    let names = std::fs::read_dir(dir).expect("it is listed").map(|entry| entry.expect("listed").path());
    let segments =
        names.filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("journal-")));
    segments.max().expect("there is a segment")
}

/// An open after a clean close says it restored nothing. One that finds anything but zeros within a record's most past
/// where reading stops, as a write cut short leaves, says the commit it came back to, and zeros it: a whole block of it
/// punched, which the system does here, and the rest written with zeros. The open after a clean close says nothing
/// again.
#[test]
fn an_open_says_what_it_restored_and_nothing_after_a_clean_close() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = fresh("restored");
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), None);
    let (_, commit) = db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    drop(db);
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), None, "after a clean close");
    drop(db);
    // Where reading stops is a little past the segment's header, and a record's most past it reaches nearly to the
    // segment's end: a whole block well within that, and the block after it, are a write cut short.
    let segment = newest_segment(&dir);
    let cut = 4 * BLOCK..6 * BLOCK;
    let mut file = std::fs::OpenOptions::new().write(true).open(&segment).expect("it opens");
    file.seek(SeekFrom::Start(cut.start)).expect("it seeks");
    file.write_all(&[7; 2 * BLOCK as usize]).expect("it is written");
    drop(file);
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), Some(commit), "a write cut short");
    let bytes = std::fs::read(&segment).expect("it is read");
    let at = |range: std::ops::Range<u64>| {
        &bytes[usize::try_from(range.start).unwrap()..usize::try_from(range.end).unwrap()]
    };
    assert!(at(cut).iter().all(|byte| *byte == 0), "zeroed");
    drop(db);
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), None, "after a clean close, once more");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The reads a snapshot and a write both have, for a check that asks the same of each.
trait Reads {
    fn value_with(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Error>;
    fn rows(&mut self, range: &Between, reverse: bool) -> Result<Vec<hardwood::Row>, Error>;
    fn rows_with(&mut self, range: &Between, reverse: bool, each: &mut Each<'_>) -> Result<Option<usize>, Error>;
}

type Between = (Bound<Vec<u8>>, Bound<Vec<u8>>);
type Each<'a> = dyn FnMut(&[u8], &[u8]) -> ControlFlow<usize> + 'a;

macro_rules! reads {
    ($of:ty) => {
        impl Reads for $of {
            fn value_with(&mut self, key: &[u8]) -> Result<Option<Vec<u8>>, Error> {
                self.get_with(b"t", key, <[u8]>::to_vec)
            }
            fn rows(&mut self, range: &Between, reverse: bool) -> Result<Vec<hardwood::Row>, Error> {
                self.scan(b"t", range, reverse, usize::MAX)
            }
            fn rows_with(
                &mut self,
                range: &Between,
                reverse: bool,
                each: &mut Each<'_>,
            ) -> Result<Option<usize>, Error> {
                self.scan_with(b"t", range, reverse, each)
            }
        }
    };
}
reads!(hardwood::Snap<'_>);
reads!(hardwood::Tx<'_>);

/// Keys asked for together, in order, are each answered as a get of it answers, through a snapshot and through a
/// write that has changed rows: those that are there, those that are not, a value in pages of its own. Keys out of
/// order are refused with none answered, a tree that is not there holds none of them, and the kernel's own trees
/// are not read.
#[test]
fn keys_asked_for_together_are_answered_as_a_get_of_each() {
    let dir = fresh("many-keys");
    let db = Db::open(&dir).expect("it opens");
    let key = |n: u32| format!("k{n:03}").into_bytes();
    // Every seventh value lies in pages of its own.
    let value = |n: u32, with: u8| vec![with; if n.is_multiple_of(7) { 5_000 } else { 30 }];
    db.write(|tx| (0..200).step_by(2).try_for_each(|n| tx.put(b"t", &key(n), &value(n, 1)).map(|_| ())))
        .expect("it commits");
    let keys: Vec<Vec<u8>> = (0..200).map(key).collect();
    db.read(|snap| {
        let mut answers = Vec::new();
        snap.get_many_with(b"t", &keys, |nth, value| answers.push((nth, value.map(<[u8]>::to_vec))))?;
        assert_eq!(answers.len(), keys.len());
        for (nth, key) in keys.iter().enumerate() {
            assert_eq!(answers[nth], (nth, snap.get(b"t", key)?), "key {nth}");
            assert_eq!(answers[nth].1.is_some(), nth % 2 == 0, "key {nth}");
        }
        let mut none = 0;
        snap.get_many_with(b"none", &keys, |_, value| none += usize::from(value.is_none()))?;
        assert_eq!(none, keys.len());
        assert!(matches!(snap.get_many_with(b"\0cursors", &keys, |_, _| ()), Err(Error::Reserved)));
        let refused = snap.get_many_with(b"t", &[key(2), key(1)], |nth, _| panic!("key {nth} answered"));
        assert!(matches!(refused, Err(Error::OutOfOrder)), "{refused:?}");
        Ok::<(), Error>(())
    })
    .expect("it reads");
    db.write(|tx| {
        tx.put(b"t", &key(21), &value(21, 2))?;
        tx.put(b"t", &key(28), &value(28, 2))?;
        tx.delete(b"t", &key(30))?;
        let mut answers = Vec::new();
        tx.get_many_with(b"t", &keys, |nth, value| answers.push((nth, value.map(<[u8]>::to_vec))))?;
        assert_eq!(answers.len(), keys.len());
        for (nth, key) in keys.iter().enumerate() {
            assert_eq!(answers[nth], (nth, tx.get(b"t", key)?), "key {nth} inside the write");
        }
        assert_eq!((&answers[21].1, &answers[28].1, &answers[30].1), (&Some(value(21, 2)), &Some(value(28, 2)), &None));
        let refused = tx.get_many_with(b"t", &[key(2), key(1)], |nth, _| panic!("key {nth} answered"));
        assert!(matches!(refused, Err(Error::OutOfOrder)), "{refused:?}");
        Ok::<(), Error>(())
    })
    .expect("it commits");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A value and a row given to a closure are what a get and a scan answer, on a snapshot and inside a write, which
/// sees what it wrote: forward and in reverse, between the bounds given, until the closure breaks, which is what the
/// scan then answers. A key that is not there, and a tree that is not, give the closure nothing.
#[test]
fn a_closure_is_given_what_a_get_and_a_scan_answer() {
    let dir = fresh("by-closure");
    let db = Db::open(&dir).expect("it opens");
    let key = |n: u32| format!("k{n:03}").into_bytes();
    // Every seventh value lies in pages of its own.
    let value = |n: u32, with: u8| vec![with; if n.is_multiple_of(7) { 5_000 } else { 30 }];
    db.write(|tx| (0..200).try_for_each(|n| tx.put(b"t", &key(n), &value(n, 1)).map(|_| ()))).expect("it commits");
    let some = (Bound::Excluded(key(20)), Bound::Included(key(60)));
    // Held to the rows there are, which the copying scan is also held to: it is written over the one by closure.
    fn checked(reads: &mut impl Reads, some: &Between, held: &BTreeMap<Vec<u8>, Vec<u8>>) -> Result<(), Error> {
        for n in 0..=200 {
            let key = format!("k{n:03}").into_bytes();
            assert_eq!(reads.value_with(&key)?.as_ref(), held.get(&key), "row {n}");
        }
        for reverse in [false, true] {
            let mut rows: Vec<hardwood::Row> = held
                .range::<Vec<u8>, _>((some.0.as_ref(), some.1.as_ref()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if reverse {
                rows.reverse();
            }
            assert!(reads.rows(some, reverse)? == rows, "reverse {reverse}: the rows a scan answers");
            assert_eq!(rows.len(), 40);
            let mut given = Vec::new();
            let broke = reads.rows_with(some, reverse, &mut |key, value| {
                given.push((key.to_vec(), value.to_vec()));
                ControlFlow::Continue(())
            })?;
            assert!(
                broke.is_none() && given == rows,
                "reverse {reverse}: {} rows given of {}",
                given.len(),
                rows.len()
            );
            // Broken at its tenth row, it answers what it broke with and is given no eleventh.
            let mut given = 0;
            let broke = reads.rows_with(some, reverse, &mut |key, _| {
                given += 1;
                if key == rows[9].0.as_slice() { ControlFlow::Break(given) } else { ControlFlow::Continue(()) }
            })?;
            assert_eq!((broke, given), (Some(10), 10), "reverse {reverse}");
        }
        Ok(())
    }
    let mut held: BTreeMap<Vec<u8>, Vec<u8>> = (0..200).map(|n| (key(n), value(n, 1))).collect();
    db.read(|snap| {
        checked(snap, &some, &held)?;
        // A tree that is not there holds nothing, and the kernel's own are not read.
        assert_eq!(snap.get_with(b"none", &key(1), |_| ())?, None);
        assert_eq!(snap.scan_with(b"none", &some, false, |_, _| ControlFlow::Break(()))?, None);
        assert!(matches!(snap.get_with(b"\0cursors", &key(1), |_| ()), Err(Error::Reserved)));
        assert!(matches!(
            snap.scan_with(b"\0cursors", &some, false, |_, _| ControlFlow::Break(())),
            Err(Error::Reserved)
        ));
        Ok::<(), Error>(())
    })
    .expect("it reads");
    db.write(|tx| {
        // What the write put, put over and deleted is what its reads are given.
        tx.put(b"t", &key(21), &value(21, 2))?;
        tx.put(b"t", &key(28), &value(28, 2))?;
        tx.delete(b"t", &key(30))?;
        tx.put(b"t", b"k030a", b"between")?;
        held.insert(key(21), value(21, 2));
        held.insert(key(28), value(28, 2));
        held.remove(&key(30));
        held.insert(b"k030a".to_vec(), b"between".to_vec());
        checked(tx, &some, &held)?;
        assert_eq!(tx.get_with(b"t", &key(21), |value| value.to_vec())?, Some(value(21, 2)));
        assert_eq!(tx.get_with(b"t", &key(28), |value| (value.len(), value[0]))?, Some((5_000, 2)));
        assert_eq!(tx.get_with(b"t", &key(30), |_| ())?, None);
        assert_eq!(tx.get_with(b"none", &key(1), |_| ())?, None);
        assert!(matches!(
            tx.scan_with(b"\0cursors", &some, false, |_, _| ControlFlow::Break(())),
            Err(Error::Reserved)
        ));
        Ok::<(), Error>(())
    })
    .expect("it commits");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Two openers that commit and wait by turns, neither ever stopped while it holds the sync lock, give up on it
/// nowhere: the count a reading sums is none. Where it is more than none, a holder stopped, which the kernel's own
/// checks of the give-up reach (`crates/kernel/tests/group_sync.rs`).
#[test]
fn openers_that_are_never_stopped_give_up_on_the_sync_lock_nowhere() {
    let dir = fresh("passed");
    let (one, two) = (Db::open(&dir).expect("it opens"), Db::open(&dir).expect("it joins"));
    for n in 0..20u8 {
        let db = if n % 2 == 0 { &one } else { &two };
        let (_, commit) = db.write(|tx| tx.put(b"t", &[n], b"v")).expect("it is committed");
        assert_eq!(db.wait_durable(commit.seq), Ok(Durability::Durable));
    }
    assert_eq!((one.sync_lock_passed(), two.sync_lock_passed()), (0, 0));
    let _ = std::fs::remove_dir_all(&dir);
}
