//! A database opened to read (`ReadOnly`, `docs/design.md`, Read-only media): it reads every commit the journal
//! holds, a writer's still open among them, and changes nothing in the directory, every name and every byte of it.
//! It has nothing that writes. A mount that is read-only in fact is elmdb's check, in its repository (#263).
#![cfg(any(unix, windows))]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use hardwood::{Db, Error, ReadOnly};

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-read-only-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Every file of the directory and its bytes.
fn everything(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("it is there")
        .map(|entry| entry.expect("it is listed").file_name().to_string_lossy().into_owned())
        .map(|name| (name.clone(), std::fs::read(dir.join(&name)).expect("it is read")))
        .collect()
}

/// Rows, each a key and its value.
type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn all(read_only: &ReadOnly) -> Result<Rows, Error> {
    read_only
        .read(|snap| snap.scan(b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX))
        .map(|(rows, _)| rows)
}

#[test]
fn a_database_opened_to_read_reads_every_commit_and_changes_nothing() {
    let dir = fresh("closed");
    let db = Db::open(&dir).expect("it is made");
    for n in 0..30u32 {
        db.write(|tx| tx.put(b"t", &n.to_be_bytes(), b"v")).expect("it is committed");
    }
    // A writer still open: what it committed is in the journal past any checkpoint it took.
    let before = everything(&dir);
    let read_only = ReadOnly::open(&dir).expect("it opens");
    assert_eq!(all(&read_only).map(|rows| rows.len()), Ok(30));
    assert_eq!(everything(&dir), before, "the open and its read changed nothing");
    drop(read_only);
    // And once the writer has closed.
    drop(db);
    let before = everything(&dir);
    let read_only = ReadOnly::open(&dir).expect("it opens");
    let rows = all(&read_only).expect("it is read");
    assert_eq!(rows.len(), 30);
    assert_eq!(rows.last(), Some(&(29u32.to_be_bytes().to_vec(), b"v".to_vec())));
    assert_eq!(everything(&dir), before, "the open and its read changed nothing");
    drop(read_only);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_directory_with_no_database_is_refused_and_nothing_is_made() {
    let dir = fresh("none");
    assert!(ReadOnly::open(&dir).is_err());
    assert!(!dir.exists(), "the directory is not made");
    std::fs::create_dir_all(&dir).expect("it is made");
    assert!(ReadOnly::open(&dir).is_err());
    assert_eq!(everything(&dir), BTreeMap::new(), "nothing is made in it");
    let _ = std::fs::remove_dir_all(&dir);
}
