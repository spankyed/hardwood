//! What an open says it restored, over the real system: a write cut short, then a shorter write, then a clean close.

#![cfg(any(unix, windows))]

use std::path::{Path, PathBuf};

use hardwood::Db;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-restored-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The newest journal segment of the database in `dir`.
fn newest_segment(dir: &Path) -> PathBuf {
    let names = std::fs::read_dir(dir).expect("it is listed").map(|entry| entry.expect("listed").path());
    let segments =
        names.filter(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("journal-")));
    segments.max().expect("there is a segment")
}

/// The first and the last byte at which two readings of a file differ.
fn differs(before: &[u8], after: &[u8]) -> (usize, usize) {
    let other = |at: usize| before.get(at) != after.get(at);
    let first = (0..after.len()).find(|at| other(*at)).expect("they differ");
    let last = (0..after.len()).rev().find(|at| other(*at)).expect("they differ");
    (first, last)
}

/// A commit's record cut short, the whole length of it left past where reading stops; an open, which says the commit
/// it came back to; then a write shorter than the record that was cut, a clean close, and an open, which says nothing:
/// the end of the longer record is not there past the shorter one to be found again. The row the shorter write put is
/// read, and none of the cut commit's.
#[test]
fn an_open_after_a_recovery_a_shorter_write_and_a_clean_close_says_nothing() {
    let dir = fresh("shorter");
    let db = Db::open(&dir).expect("it opens");
    let (_, kept) = db.write(|tx| tx.put(b"t", b"kept", b"1")).expect("it is committed");
    drop(db);
    let segment = newest_segment(&dir);
    let before = std::fs::read(&segment).expect("it is read");
    // A long commit: forty rows of two hundred bytes, in one record.
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| (0..40_u8).try_for_each(|n| tx.put(b"t", &[b'l', n], &[n; 200]).map(|_| ())))
        .expect("it is committed");
    drop(db);
    assert_eq!(newest_segment(&dir), segment, "the long commit is in the same segment");
    let mut after = std::fs::read(&segment).expect("it is read");
    let (first, last) = differs(&before, &after);
    assert!(last - first > 40 * 200, "the long commit's record, {first} to {last}");
    // Cut short: the file as it was before the long commit, but for the far end of what the commit wrote, which a
    // write cut short may leave where its beginning never reached the medium.
    let left = last - 1024..=last;
    assert!(after[left.clone()].iter().any(|byte| *byte != 0), "what is left is not zeros");
    let mut cut = before.clone();
    cut.resize(after.len(), 0);
    cut[left.clone()].copy_from_slice(&after[left.clone()]);
    std::fs::write(&segment, &cut).expect("it is written");
    after.clear();
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), Some(kept), "a write cut short");
    // A write shorter than the one that was cut.
    let (_, short) = db.write(|tx| tx.put(b"t", b"short", b"2")).expect("it is committed");
    drop(db);
    let now = std::fs::read(&segment).expect("it is read");
    let ends = (first..now.len()).rev().find(|at| now[*at] != 0).expect("the shorter write is there");
    assert!(ends < *left.start(), "the shorter write ends before what was left: {ends}, {left:?}");
    assert!(now[left].iter().all(|byte| *byte == 0), "what was left past it is zeros");
    let db = Db::open(&dir).expect("it opens");
    assert_eq!(db.restored(), None, "after a recovery, a shorter write and a clean close");
    let (rows, seq) = db
        .read(|snap| snap.scan(b"t", &(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), false, 100))
        .expect("it is read");
    let keys: Vec<&[u8]> = rows.iter().map(|(key, _)| key.as_slice()).collect();
    assert_eq!(keys, vec![&b"kept"[..], b"short"], "the shorter write's row, and none of the cut commit's");
    assert_eq!(seq, short.seq);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
