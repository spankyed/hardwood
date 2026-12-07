//! Values through the door, over the real system: one appended to in many writes, and one staged a piece at a time,
//! sealed and linked, each read back as its bytes, and again once the database is opened again.

#![cfg(any(unix, windows))]

use std::path::PathBuf;

use hardwood::{Db, Error};
use hardwood_kernel::commit;
use hardwood_kernel::lockfile::LEASES;

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-values-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// `len` bytes that differ from page to page and from `seed` to `seed`, so a page out of place reads as wrong.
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

fn read(db: &Db, key: &[u8]) -> Option<Vec<u8>> {
    db.read(|snap| snap.get(b"t", key)).expect("it is read").0
}

/// The sizes of the appends: a byte, less than a page, a page and a little, many pages, and back down.
const APPENDS: [usize; 9] = [1, 700, 4097, 3, 40_000, 12, 4096, 300_000, 5];

#[test]
fn a_value_appended_to_in_many_writes_reads_as_its_bytes_and_again_once_opened_again() {
    let dir = fresh("append");
    let db = Db::open(&dir).expect("it opens");
    let mut whole = Vec::new();
    for (seed, len) in APPENDS.iter().enumerate() {
        let more = bytes(seed as u64, *len);
        let ((), _) = db
            .write(|tx| {
                let was = tx.append(b"t", b"log", &more)?;
                assert_eq!(was, !whole.is_empty(), "a value was there");
                Ok::<_, Error>(())
            })
            .expect("it is committed");
        whole.extend_from_slice(&more);
        assert!(read(&db, b"log").as_deref() == Some(&whole[..]), "after {} bytes", whole.len());
    }
    // Two appends in one write, and one given up with the write.
    db.write(|tx| {
        tx.append(b"t", b"log", b"one")?;
        tx.append(b"t", b"log", b"two")
    })
    .expect("it is committed");
    whole.extend_from_slice(b"onetwo");
    let refused = db.write(|tx| {
        tx.append(b"t", b"log", &bytes(99, 9000))?;
        Err::<(), _>(Error::Reserved)
    });
    assert_eq!(refused.map(|_| ()), Err(Error::Reserved));
    assert!(read(&db, b"log").as_deref() == Some(&whole[..]), "what was given up is not there");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(read(&db, b"log").as_deref() == Some(&whole[..]), "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pieces of every size about a page: a value's bytes given in these, over and over, cross each page edge in each
/// way there is, short of it, on it and past it.
const PIECES: [usize; 7] = [1, 4095, 4096, 4097, 3, 8192, 10_000];

#[test]
fn a_value_staged_a_piece_at_a_time_is_sealed_linked_and_read_as_its_bytes() {
    let dir = fresh("staged");
    let db = Db::open(&dir).expect("it opens");
    // Longer than a cell, a page and a little, many pages and one byte past, and short enough for a cell.
    for (seed, len) in [(1, 1025), (2, 4097), (3, 1 << 20 | 1), (4, 1024), (5, 0)] {
        let value = bytes(seed, len);
        let mut staged = db.stage(len as u64).expect("it is staged");
        let mut at = 0;
        for piece in PIECES.iter().cycle() {
            if at == len {
                break;
            }
            let end = (at + piece).min(len);
            staged.fill(&value[at..end]).expect("it is filled");
            at = end;
        }
        let sealed = staged.seal().expect("it is sealed");
        let key = format!("staged-{len}");
        db.write(|tx| tx.link(b"t", key.as_bytes(), &sealed)).expect("it is linked");
        drop(sealed);
        assert!(read(&db, key.as_bytes()).as_deref() == Some(&value[..]), "{len} bytes");
    }
    // A staged value appended to.
    let mut whole = bytes(3, 1 << 20 | 1);
    db.write(|tx| tx.append(b"t", b"staged-1048577", b"after")).expect("it is committed");
    whole.extend_from_slice(b"after");
    assert!(read(&db, b"staged-1048577").as_deref() == Some(&whole[..]), "appended to");
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(read(&db, b"staged-1048577").as_deref() == Some(&whole[..]), "once opened again");
    assert!(read(&db, b"staged-4097").as_deref() == Some(&bytes(2, 4097)[..]), "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_staged_value_given_more_or_fewer_bytes_than_it_was_staged_as_is_refused_and_takes_nothing() {
    let dir = fresh("length");
    let db = Db::open(&dir).expect("it opens");
    for len in [10_u64, 9000] {
        let sevens = |n: u64| vec![7; usize::try_from(n).expect("it is short")];
        let mut staged = db.stage(len).expect("it is staged");
        assert_eq!(staged.fill(&sevens(len + 1)), Err(Error::Length { staged: len, written: len + 1 }));
        staged.fill(&[7; 6]).expect("it is filled");
        assert_eq!(staged.fill(&sevens(len - 5)), Err(Error::Length { staged: len, written: len + 1 }));
        staged.fill(&sevens(len - 7)).expect("what fits is taken");
        let mut staged = match staged.seal() {
            Err(Error::Length { staged, written }) => {
                assert_eq!((staged, written), (len, len - 1));
                db.stage(len).expect("it is staged again")
            }
            other => panic!("sealed one byte short: {other:?}"),
        };
        staged.fill(&sevens(len)).expect("it is filled");
        let sealed = staged.seal().expect("it is sealed");
        db.write(|tx| tx.link(b"t", b"k", &sealed)).expect("it is linked");
        assert_eq!(read(&db, b"k"), Some(sevens(len)));
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every lease held by values staged, the next is told there is none, and one is had once a value is let go.
#[test]
fn a_value_staged_while_every_lease_is_held_is_told_there_is_none() {
    let dir = fresh("no-lease");
    let db = Db::open(&dir).expect("it opens");
    let held: Vec<_> = (0..LEASES).map(|_| db.stage(5000).expect("a lease is there")).collect();
    assert_eq!(db.stage(5000).map(|_| ()), Err(Error::NoLease));
    drop(held);
    assert_eq!(db.stage(5000).map(|_| ()), Ok(()));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_staged_value_let_go_or_linked_gives_its_lease_back() {
    let dir = fresh("leases");
    let db = Db::open(&dir).expect("it opens");
    let sealed = |round: usize| {
        let mut staged = db.stage(5000).expect("a lease is there");
        staged.fill(&bytes(round as u64, 5000)).expect("it is filled");
        staged.seal().expect("it is sealed")
    };
    // More than there are leases of each way of letting one go: dropped as staged, refused as it is sealed, dropped
    // as sealed, outside a write and inside one, linked and dropped after the write, and linked and dropped inside it.
    for round in 0..LEASES + 2 {
        drop(db.stage(5000).expect("a lease is given back when it is let go"));
        assert!(db.stage(5000).expect("a lease is there").seal().is_err(), "it is sealed short");
        drop(sealed(round));
        let unlinked = sealed(round);
        let given_up = db.write(move |_| {
            drop(unlinked);
            Err::<(), _>(Error::Reserved)
        });
        assert_eq!(given_up.map(|_| ()), Err(Error::Reserved));
        let mut staged = db.stage(5000).expect("a lease is there");
        staged.fill(&[1]).expect("it is filled");
        let given_up = db.write(move |_| {
            drop(staged);
            Err::<(), _>(Error::Reserved)
        });
        assert_eq!(given_up.map(|_| ()), Err(Error::Reserved));
        let mut staged = db.stage(5000).expect("a lease is there");
        staged.fill(&bytes(round as u64, 5000)).expect("it is filled");
        let sealed = staged.seal().expect("it is sealed");
        db.write(|tx| tx.link(b"t", format!("after-{round}").as_bytes(), &sealed)).expect("it is linked");
        drop(sealed);
        let mut staged = db.stage(5000).expect("a lease is given back when its value is linked");
        staged.fill(&bytes(round as u64, 5000)).expect("it is filled");
        let sealed = staged.seal().expect("it is sealed");
        db.write(move |tx| tx.link(b"t", format!("inside-{round}").as_bytes(), &sealed)).expect("it is linked");
    }
    assert_eq!(db.stage(5000).map(|_| ()), Ok(()), "every lease was given back");
    assert!(read(&db, b"inside-3").as_deref() == Some(&bytes(3, 5000)[..]));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lease_let_go_inside_a_write_is_given_up_with_the_database() {
    let dir = fresh("closed");
    let db = Db::open(&dir).expect("it opens");
    let mut staged = db.stage(5000).expect("it is staged");
    staged.fill(&bytes(1, 5000)).expect("it is filled");
    let sealed = staged.seal().expect("it is sealed");
    let given_up = db.write(move |_| {
        drop(sealed);
        Err::<(), _>(Error::Reserved)
    });
    assert_eq!(given_up.map(|_| ()), Err(Error::Reserved));
    drop(db);
    // What it leased went with its own lock, and is ended by the next to lease.
    let db = Db::open(&dir).expect("it opens again");
    let held: Vec<_> = (0..LEASES).map(|_| db.stage(5000).expect("every lease is there")).collect();
    drop(held);
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_sealed_value_is_linked_once() {
    let dir = fresh("once");
    let db = Db::open(&dir).expect("it opens");
    let mut staged = db.stage(5000).expect("it is staged");
    staged.fill(&bytes(1, 5000)).expect("it is filled");
    let sealed = staged.seal().expect("it is sealed");
    let twice = db.write(|tx| {
        tx.link(b"t", b"one", &sealed)?;
        tx.link(b"t", b"two", &sealed)
    });
    assert_eq!(twice.map(|_| ()), Err(Error::from(commit::Error::NotLeased)), "twice in one write");
    assert_eq!(read(&db, b"one"), None, "the write was refused whole");
    db.write(|tx| tx.link(b"t", b"one", &sealed)).expect("it is linked once");
    let again = db.write(|tx| tx.link(b"t", b"two", &sealed));
    assert_eq!(again.map(|_| ()), Err(Error::from(commit::Error::NotLeased)), "again in another");
    assert_eq!(read(&db, b"two"), None);
    assert!(read(&db, b"one").as_deref() == Some(&bytes(1, 5000)[..]));
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// More values longer than a journal record holds than there are leases, put in one write, and bytes as long appended
/// in another: each read as it was put, and again once the database is opened again.
#[test]
fn values_longer_than_a_record_are_put_and_appended_inside_a_write() {
    let dir = fresh("long");
    let db = Db::open(&dir).expect("it opens");
    let values: Vec<Vec<u8>> = (0..LEASES as u64 + 4).map(|n| bytes(100 + n, (1 << 20) + 4096 * n as usize)).collect();
    db.write(|tx| {
        for (n, value) in values.iter().enumerate() {
            tx.put(b"t", format!("long{n:03}").as_bytes(), value)?;
        }
        Ok::<_, Error>(())
    })
    .expect("they are put");
    let more = bytes(7, 3 << 20);
    db.write(|tx| tx.append(b"t", b"long000", &more)).expect("they are appended");
    let mut first = values[0].clone();
    first.extend_from_slice(&more);
    assert!(read(&db, b"long000") == Some(first.clone()));
    for (n, value) in values.iter().enumerate().skip(1) {
        assert!(read(&db, format!("long{n:03}").as_bytes()).as_ref() == Some(value), "{n}");
    }
    drop(db);
    let db = Db::open(&dir).expect("it opens again");
    assert!(read(&db, b"long000") == Some(first), "once opened again");
    assert!(read(&db, b"long067").as_ref() == values.get(67), "once opened again");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}
