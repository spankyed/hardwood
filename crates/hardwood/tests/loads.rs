//! Trees built aside through the door, over the real system: rows given in order, sealed, and planted by a write, in
//! place of a tree there or where none is; read as their rows, and again once the database is opened again; and what is
//! let go unplanted given back.

#![cfg(any(unix, windows))]

use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::PathBuf;

use hardwood::{Db, Error};
use hardwood_kernel::commit;
use hardwood_kernel::lockfile::LEASES;
use hardwood_kernel::tree::LOAD_EXTENT;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-loads-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `len` bytes that differ from `seed` to `seed`.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[3]
        })
        .collect()
}

/// `count` rows, one in nine with a value longer than a cell and one in nine with a key longer than one.
fn rows(seed: u64, count: u64) -> Rows {
    (0..count)
        .map(|n| {
            let mut key = format!("{seed}/{n:07}").into_bytes();
            let len = if n % 9 == 4 { 2000 + (n as usize * 131) % 20_000 } else { (n as usize * 7) % 80 };
            if n % 9 == 7 {
                key.extend(bytes(n, 1500));
            }
            (key, bytes(seed * 7919 + n, len))
        })
        .collect()
}

fn read(db: &Db, tree: &[u8]) -> Rows {
    let all = (Bound::Unbounded, Bound::Unbounded);
    db.read(|snap| snap.scan(tree, &all, false, usize::MAX)).expect("it is read").0.into_iter().collect()
}

fn loaded(db: &Db, rows: &Rows) -> hardwood::Loaded {
    let mut loading = db.load();
    for (key, value) in rows {
        loading.put(key, value).expect("it is given");
    }
    loading.seal().expect("it is sealed")
}

#[test]
fn a_tree_loaded_and_planted_reads_as_its_rows_and_again_once_opened_again() {
    let dir = fresh("planted");
    let db = Db::open(&dir).expect("it opens");
    let rows = rows(1, 20_000);
    let loaded = loaded(&db, &rows);
    assert_eq!(loaded.count(), 20_000);
    db.write(|tx| tx.plant(b"t", &loaded)).expect("it is planted");
    drop(loaded);
    assert!(read(&db, b"t") == rows, "as it was given");
    db.write(|tx| tx.put(b"t", b"1/0000003", b"changed")).expect("it is committed");
    let mut changed = rows.clone();
    changed.insert(b"1/0000003".to_vec(), b"changed".to_vec());
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(read(&db, b"t") == changed, "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A restore's shape: a tree there taken away and a load planted in its place in one write, which another write's
/// reads see whole or not at all; a load of nothing planted as an empty tree; and a name a tree has refused.
#[test]
fn a_load_is_planted_in_place_of_a_tree_there_in_one_write() {
    let dir = fresh("restore");
    let db = Db::open(&dir).expect("it opens");
    let old = rows(2, 3000);
    for (key, value) in &old {
        db.write(|tx| tx.put(b"t", key, value)).expect("it is committed");
    }
    let new = rows(3, 5000);
    let loaded = loaded(&db, &new);
    let refused = db.write(|tx| tx.plant(b"t", &loaded));
    assert_eq!(refused.map(|_| ()), Err(Error::TreeThere));
    assert!(read(&db, b"t") == old, "refused, it is as it was");
    db.write(|tx| {
        tx.drop_tree(b"t")?;
        tx.plant(b"t", &loaded)
    })
    .expect("it is planted in its place");
    assert!(read(&db, b"t") == new);
    let again = db.write(|tx| tx.plant(b"u", &loaded));
    assert_eq!(again.map(|_| ()), Err(Error::from(commit::Error::NotLeased)), "planted once");
    let nothing = db.load().seal().expect("it is sealed");
    assert_eq!(nothing.count(), 0);
    db.write(|tx| tx.plant(b"empty", &nothing)).expect("an empty tree is made");
    assert!(read(&db, b"empty").is_empty());
    assert_eq!(db.write(|tx| tx.drop_tree(b"empty")).map(|(was, _)| was), Ok(true));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_key_out_of_order_is_refused_and_the_load_goes_on() {
    let dir = fresh("order");
    let db = Db::open(&dir).expect("it opens");
    let mut loading = db.load();
    loading.put(b"b", b"1").expect("it is given");
    assert_eq!(loading.put(b"a", b"2"), Err(Error::OutOfOrder));
    assert_eq!(loading.put(b"b", b"2"), Err(Error::OutOfOrder));
    loading.put(b"c", b"3").expect("it is given");
    let loaded = loading.seal().expect("it is sealed");
    db.write(|tx| tx.plant(b"t", &loaded)).expect("it is planted");
    let expected: Rows = [(b"b".to_vec(), b"1".to_vec()), (b"c".to_vec(), b"3".to_vec())].into();
    assert_eq!(read(&db, b"t"), expected);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// More times than there are leases, of each way a load is let go: dropped as it is loading, dropped sealed, outside a
/// write and inside one, and planted. Every lease is there after.
#[test]
fn a_load_let_go_or_planted_gives_its_leases_back() {
    let dir = fresh("leases");
    let db = Db::open(&dir).expect("it opens");
    // Enough rows to lease more than once.
    let rows = rows(4, 600);
    for round in 0..LEASES + 2 {
        let mut loading = db.load();
        for (key, value) in rows.iter().take(300) {
            loading.put(key, value).expect("it is given");
        }
        drop(loading);
        drop(loaded(&db, &rows));
        let unplanted = loaded(&db, &rows);
        let given_up = db.write(move |_| {
            drop(unplanted);
            Err::<(), _>(Error::Reserved)
        });
        assert_eq!(given_up.map(|_| ()), Err(Error::Reserved));
        let planted = loaded(&db, &rows);
        let name = format!("t{}", round % 3);
        db.write(|tx| {
            tx.drop_tree(name.as_bytes())?;
            tx.plant(name.as_bytes(), &planted)
        })
        .expect("it is planted");
    }
    let held: Vec<_> = (0..LEASES).map(|_| db.stage(5000).expect("every lease is there")).collect();
    drop(held);
    assert!(read(&db, b"t1") == rows);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A restore of more trees than there are leases, in one write: each tree there taken away and one built inside the
/// write planted in its place, leasing nothing. Each is read as it was given, and again once the database is opened
/// again; and a load sealed inside one write and planted by the next is refused.
#[test]
fn a_restore_of_more_trees_than_there_are_leases_is_planted_in_one_write() {
    let dir = fresh("restore-many");
    let db = Db::open(&dir).expect("it opens");
    let names: Vec<Vec<u8>> = (0..LEASES + 6).map(|n| format!("t{n}").into_bytes()).collect();
    for name in &names {
        db.write(|tx| tx.put(name, b"old", b"row")).expect("it is committed");
    }
    let given: Vec<Rows> = (0..names.len() as u64).map(|n| rows(10 + n, 300)).collect();
    db.write(|tx| {
        for (name, rows) in names.iter().zip(&given) {
            let mut loading = tx.load();
            for (key, value) in rows {
                loading.put(key, value)?;
            }
            let loaded = loading.seal()?;
            tx.drop_tree(name)?;
            tx.plant(name, &loaded)?;
        }
        Ok::<_, Error>(())
    })
    .expect("it is restored");
    assert!(names.iter().zip(&given).all(|(name, rows)| read(&db, name) == *rows), "as they were given");
    let (kept, _) = db
        .write(|tx| {
            let mut loading = tx.load();
            loading.put(b"a", b"1")?;
            loading.seal()
        })
        .expect("it is sealed");
    let later = db.write(|tx| tx.plant(b"later", &kept));
    assert_eq!(later.map(|_| ()), Err(Error::from(commit::Error::NotLeased)), "planted by the next write");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(names.iter().zip(&given).all(|(name, rows)| read(&db, name) == *rows), "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A restore at elmdb's figures (#204): 100 trees in one write, each there taken away and one built inside the write
/// planted in its place, the largest many extents long. A load inside the write leases nothing, and that is held by
/// count: every lease is taken before the write and held through it, so a load that asked for one would be refused it
/// ([`Error::NoLease`]) and the write with it. Each tree reads as it was given, and again once the database is opened
/// again.
#[test]
fn a_restore_of_a_hundred_trees_one_many_extents_long_leases_nothing() {
    const TREES: usize = 100;
    let dir = fresh("restore-hundred");
    let db = Db::open(&dir).expect("it opens");
    let names: Vec<Vec<u8>> = (0..TREES).map(|n| format!("t{n:03}").into_bytes()).collect();
    for name in &names {
        db.write(|tx| tx.put(name, b"old", b"row")).expect("it is committed");
    }
    // The largest: a load takes an extent of LOAD_EXTENT pages at a time unless one thing in it needs more
    // (`hardwood_kernel::tree::load`), and no row here does, so rows of more than sixteen extents' bytes lie in at
    // least sixteen.
    let largest = rows(1000, 24_000);
    let largest_bytes: usize = largest.iter().map(|(key, value)| key.len() + value.len()).sum();
    let extent_bytes = LOAD_EXTENT as usize * 4096;
    assert!(largest_bytes > 16 * extent_bytes, "{largest_bytes} bytes is not many extents of {extent_bytes}");
    let given: Vec<Rows> =
        (0..TREES as u64).map(|n| if n == TREES as u64 / 2 { largest.clone() } else { rows(2000 + n, 200) }).collect();
    let held: Vec<_> = (0..LEASES).map(|_| db.stage(5000).expect("a lease is there")).collect();
    assert_eq!(db.stage(5000).map(|_| ()), Err(Error::NoLease), "every lease is taken");
    // The control: a load built aside leases as it fills, and with every lease taken it is refused, so a load inside
    // the write that asked for one would be refused as well.
    let mut aside = db.load();
    let refused =
        largest.iter().try_for_each(|(key, value)| aside.put(key, value)).and_then(|()| aside.seal().map(|_| ()));
    assert_eq!(refused, Err(Error::NoLease), "a load built aside asks for a lease");
    db.write(|tx| {
        for (name, rows) in names.iter().zip(&given) {
            let mut loading = tx.load();
            for (key, value) in rows {
                loading.put(key, value)?;
            }
            let loaded = loading.seal()?;
            tx.drop_tree(name)?;
            tx.plant(name, &loaded)?;
        }
        Ok::<_, Error>(())
    })
    .expect("it is restored with no lease free");
    drop(held);
    assert!(names.iter().zip(&given).all(|(name, rows)| read(&db, name) == *rows), "as they were given");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(names.iter().zip(&given).all(|(name, rows)| read(&db, name) == *rows), "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
