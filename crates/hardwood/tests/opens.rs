//! What an open is given (`Options`): design.md's one unsafe mode, `test_no_sync`, chosen when a database is made
//! and refused by an open that does not choose it, and the other way; and a feed cap, which keeps the journal for a
//! cursor no further behind than it says.

#![cfg(any(unix, windows))]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hardwood::{Db, Error, Options};

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-opens-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// A database in `dir` made as `options` say, with a commit, and let go of.
fn made(dir: &Path, options: Options) {
    let db = Db::open_with(dir, options).expect("it is made");
    db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
}

/// Every file of the database in `dir` and its bytes: the data file, the journal's segments and the lock file, and
/// the locks' files. A process's own file is its own.
fn everything(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    std::fs::read_dir(dir)
        .expect("it is there")
        .map(|entry| entry.expect("it is listed").file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("own-"))
        .map(|name| (name.clone(), std::fs::read(dir.join(&name)).expect("it is read")))
        .collect()
}

/// A database made with `test_no_sync` begins `hardtest`, and one made without begins `hardwood`; each is refused by
/// an open of the other mode, which reads its header alone and changes no file, and opened by one of its own.
#[test]
fn a_database_is_opened_only_as_it_was_made_to_sync() {
    for no_sync in [false, true] {
        let dir = fresh(if no_sync { "made-without" } else { "made-with" });
        let (made_as, other) = if no_sync {
            (Options::default().test_no_sync(), Options::default())
        } else {
            (Options::default(), Options::default().test_no_sync())
        };
        made(&dir, made_as);
        let data = std::fs::read(dir.join("data")).expect("it is there");
        assert_eq!(&data[..8], if no_sync { b"hardtest" } else { b"hardwood" });
        let before = everything(&dir);
        let refused = Db::open_with(&dir, other).map(drop);
        assert_eq!(refused, Err(Error::TestNoSync { file_syncs: !no_sync }), "{no_sync}");
        assert_eq!(everything(&dir), before, "{no_sync}: nothing was changed");
        let db = Db::open_with(&dir, made_as).expect("it opens");
        let (a, _) = db.read(|snap| snap.get(b"t", b"a")).expect("it is read");
        assert_eq!(a, Some(b"1".to_vec()));
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A database this thread has open is the same one to a second open, which is refused if it says the other mode.
#[test]
fn a_database_open_already_is_refused_to_an_open_of_the_other_mode() {
    let dir = fresh("open-already");
    let db = Db::open_with(&dir, Options::default().test_no_sync()).expect("it is made");
    assert_eq!(Db::open(&dir).map(drop), Err(Error::TestNoSync { file_syncs: false }));
    let again = Db::open_with(&dir, Options::default().test_no_sync()).expect("it is the same one");
    again.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let (a, _) = db.read(|snap| snap.get(b"t", b"a")).expect("it is read");
    assert_eq!(a, Some(b"1".to_vec()), "what one committed the other reads: they are one");
    drop((db, again));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A cursor left at the first commit while 36 MiB is written after it, past twice the bound at which a write
/// checkpoints, the journal being kept from the checkpoint before the newest:
/// the journal is kept for it by default, and not past a cap of one segment, after which the commits after it
/// are answered as no longer there.
#[test]
fn a_feed_cap_keeps_the_journal_for_a_cursor_no_further_behind_than_it_says() {
    for cap in [None, Some(1)] {
        let dir = fresh(&format!("feed-cap-{cap:?}"));
        let options = cap.map_or(Options::default(), |segments| Options::default().feed_cap_segments(segments));
        let db = Db::open_with(&dir, options).expect("it opens");
        let (_, first) = db
            .write(|tx| {
                tx.put(b"t", b"first", b"1")?;
                let at = tx.reads_from()?;
                tx.advance(b"consumer", None, at)
            })
            .expect("it is committed");
        for n in 0..120u32 {
            db.write(|tx| tx.put(b"t", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
        }
        let held = db.changes(first.seq).expect("read");
        assert_eq!(held.is_some(), cap.is_none(), "{cap:?}");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The cap a feed's cursor is kept for unless one is given is four of the door's segments, 64 MiB (W22): a cursor left
/// at the first commit while 90 MiB is written after it is answered that the journal no longer holds what followed.
#[test]
fn a_cursor_further_behind_than_the_cap_unless_one_is_given_is_answered_as_no_longer_held() {
    let dir = fresh("feed-cap-default");
    let db = Db::open_with(&dir, Options::default().test_no_sync()).expect("it opens");
    let (_, first) = db
        .write(|tx| {
            tx.put(b"t", b"first", b"1")?;
            let at = tx.reads_from()?;
            tx.advance(b"consumer", None, at)
        })
        .expect("it is committed");
    for n in 0..300u32 {
        db.write(|tx| tx.put(b"t", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
    }
    assert_eq!(db.changes(first.seq).expect("read"), None, "the journal is not kept past four segments");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A feed cap given by a second open of a database this thread has open is the one it keeps once its process
/// attaches again: opened with none, opened again with a cap of one segment, its process expired by a recovery
/// another made, its cursor's journal is not kept past the cap however much is written after.
#[test]
fn a_feed_cap_given_by_a_later_open_is_kept_when_the_process_attaches_again() {
    use hardwood_format::file::Header;
    use hardwood_kernel::commit::Hold;
    use hardwood_kernel::journal::LEAST;
    let dir = fresh("feed-cap-again");
    let db = Db::open(&dir).expect("it opens");
    let again = Db::open_with(&dir, Options::default().feed_cap_segments(1)).expect("it is the same one");
    db.write(|tx| tx.put(b"t", b"a", b"1")).expect("it is committed");
    let bytes = std::fs::read(dir.join("data")).expect("it is there");
    let header = Header::from_bytes(&bytes[..Header::BYTES]).expect("it is whole");
    let mut other = Hold::join(hardwood_sys::Directory::open(&dir).expect("it opens"), header.database(), LEAST, 1)
        .expect("it is joined");
    other.lock_file().poison();
    other.recover().expect("it recovers, and the door's process is expired");
    drop(other);
    let (_, first) = again
        .write(|tx| {
            tx.put(b"t", b"first", b"1")?;
            let at = tx.reads_from()?;
            tx.advance(b"consumer", None, at)
        })
        .expect("it attaches again and is committed");
    for n in 0..120u32 {
        db.write(|tx| tx.put(b"t", &n.to_be_bytes(), &[n as u8; 300 << 10])).expect("it is committed");
    }
    assert_eq!(db.changes(first.seq).expect("read"), None, "the journal is not kept past the cap");
    drop((db, again));
    let _ = std::fs::remove_dir_all(&dir);
}
