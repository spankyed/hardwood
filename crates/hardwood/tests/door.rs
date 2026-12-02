//! The door over the real system, in a temporary directory: a step's nested units, the output gate, a count and an
//! offset, two openers hearing each other's commits, and a database opened again.

#![cfg(any(unix, windows))]

use std::ops::Bound;
use std::path::PathBuf;

use hardwood::{Db, Durability, Error};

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
        let heard = db.wait_for_commit(seen).expect("it hears");
        let value = db.read(|snap| snap.get(b"t", b"b")).map(|(found, _)| found);
        (seen, heard, value)
    });
    // The next commit comes after the listener has seen what it waits past.
    seen_it.recv().expect("the listener is there");
    let (_, second) = db.write(|tx| tx.put(b"t", b"b", b"2")).expect("it is committed");
    let (seen, heard, value) = listener.join().expect("it ran");
    assert_eq!(seen, first.seq);
    assert_eq!(heard, second.seq);
    assert_eq!(value, Ok(Some(b"2".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}
