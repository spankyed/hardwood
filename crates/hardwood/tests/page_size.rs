//! A database made with pages of another size (`Options::page_size`): it reads back what it wrote at that size, opened
//! again with another it keeps its own, and a size no database is made with is refused before anything is made.

#![cfg(any(unix, windows))]

use std::ops::Bound;
use std::path::PathBuf;

use hardwood::{Db, Error, Options};

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-page-size-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Rows enough for a tree of several levels at any page size, some with values in pages of their own.
fn rows() -> Vec<(Vec<u8>, Vec<u8>)> {
    (0..3_000u32)
        .map(|n| {
            let len = if n % 97 == 0 { 40_000 } else { 20 + (n as usize * 13) % 300 };
            (format!("row/{n:06}").into_bytes(), vec![n as u8; len])
        })
        .collect()
}

fn all(db: &Db) -> Vec<(Vec<u8>, Vec<u8>)> {
    let everything = (Bound::Unbounded, Bound::Unbounded);
    db.read(|snap| snap.scan(b"t", &everything, false, usize::MAX)).expect("it is read").0
}

#[test]
fn a_database_made_with_larger_pages_reads_back_what_it_wrote_and_keeps_its_size() {
    let given = rows();
    for bytes in [8192, 16_384, 65_536] {
        let dir = fresh(&format!("made-{bytes}"));
        let db = Db::open_with(&dir, Options::default().page_size(bytes)).expect("it is made");
        assert_eq!(db.page_size(), bytes);
        for chunk in given.chunks(500) {
            db.write(|tx| chunk.iter().try_for_each(|(key, value)| tx.put(b"t", key, value).map(|_| ())))
                .expect("it is committed");
        }
        assert!(all(&db) == given, "{bytes}: as it was written");
        drop(db);
        // Opened again with another size, or none, it is at the size it was made with.
        for asked in [Options::default(), Options::default().page_size(4096)] {
            let db = Db::open_with(&dir, asked).expect("it opens");
            assert_eq!(db.page_size(), bytes, "{bytes}: opened again as {asked:?}");
            assert!(all(&db) == given, "{bytes}: opened again");
        }
        let data = std::fs::metadata(dir.join("data")).expect("it is there").len();
        assert_eq!(data % u64::from(bytes), 0, "{bytes}: the file is of whole pages");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_database_made_with_no_page_size_said_has_pages_of_4_kib() {
    let dir = fresh("default");
    let db = Db::open(&dir).expect("it is made");
    assert_eq!(db.page_size(), 4096);
    drop(db);
    let db = Db::open_with(&dir, Options::default().page_size(16_384)).expect("it opens");
    assert_eq!(db.page_size(), 4096, "made at 4 KiB, it stays so");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_page_size_no_database_is_made_with_is_refused_and_nothing_is_made() {
    for bytes in [0, 512, 2048, 4095, 6144, 131_072, u32::MAX] {
        let dir = fresh(&format!("refused-{bytes}"));
        let refused = Db::open_with(&dir, Options::default().page_size(bytes)).map(|_| ());
        assert_eq!(refused, Err(Error::PageSize { bytes }));
        assert!(!dir.exists(), "{bytes}: nothing is made");
    }
    for bytes in [4096, 8192, 32_768, 65_536] {
        let dir = fresh(&format!("taken-{bytes}"));
        let db = Db::open_with(&dir, Options::default().page_size(bytes)).expect("it is made");
        assert_eq!(db.page_size(), bytes);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
