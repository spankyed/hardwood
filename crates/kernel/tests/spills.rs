//! Values that lie in pages of their own, at lengths the other checks do not reach: one of more than the pieces an
//! append reads it in, appended to before it has a head, and one with a head over several runs, written again.

use hardwood_format::PageNumber;
use hardwood_format::seq::Seq;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;

fn made() -> Db<Sim> {
    Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

/// Bytes no others are: what is put or appended at the `n`th time, `len` of them.
fn bytes(n: usize, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at / 251) as u8 ^ (at % 251) as u8 ^ (n as u8).wrapping_mul(37)).collect()
}

fn commit(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) {
    db.begin().expect("no write is open");
    write(db);
    db.commit().expect("it is committed");
}

/// A value put whole has no head, and its first append reads all of it to take its hash on. Past a megabyte that is
/// read in pieces, the last of them shorter: the value appended to reads as its bytes, at every length about the
/// piece.
#[test]
fn a_value_of_more_than_a_megabyte_with_no_head_is_appended_to() {
    for len in [256 * PAGE + 300, 300 * PAGE + 300, 511 * PAGE + 1, 513 * PAGE + 7] {
        let mut db = made();
        let mut value = bytes(1, len);
        commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
        let more = bytes(2, 3 * PAGE + 11);
        commit(&mut db, |db| assert_eq!(db.append(b"t", b"v", &more), Ok(true), "{len} bytes"));
        value.extend_from_slice(&more);
        db.forget();
        assert_eq!(db.get(At::Newest, b"t", b"v"), Ok(Some(value)), "{len} bytes");
    }
}

/// What a checkpointer writes again is the bytes that are there: a value appended to, with a head and several runs
/// and a last page it does not fill, is written again where it lies, the file is as it was, and the value reads as its
/// bytes.
#[test]
fn a_value_with_a_head_over_several_runs_written_again_leaves_the_file_as_it_was() {
    let mut db = made();
    let mut value = bytes(1, 256 * PAGE + 300);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    for n in 2..6 {
        let more = bytes(n, n * PAGE + 7 * n);
        commit(&mut db, |db| assert_eq!(db.append(b"t", b"v", &more), Ok(true)));
        value.extend_from_slice(&more);
    }
    assert!(!value.len().is_multiple_of(PAGE));
    let newest = db.seq(At::Newest).expect("it is there");
    let file = db.store().file().bytes().to_vec();
    db.write_again(Seq::NONE, newest).expect("it is written again");
    assert!(db.store().file().bytes() == file.as_slice(), "writing again changed the file");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    assert_eq!(db.get(At::Newest, b"t", b"v"), Ok(Some(value)));
}

/// The first page of the file whose bytes begin with `len` of `byte`, if one does.
fn page_of(file: &[u8], byte: u8, len: usize) -> Option<usize> {
    file.chunks(PAGE).position(|page| page[..len].iter().all(|b| *b == byte))
}

/// Crafted (W3c): a value put and put over in one write, and one put and deleted, write no page; and the last page of
/// the value that is written is zeros past the value's end, read from the file. It is laid in pages a deleted value
/// had, which the commits after it took and freed again: bytes are planted in them first, so that what was there before
/// is known, and the zeros are what the commit wrote.
#[test]
fn a_value_put_over_or_deleted_in_its_write_writes_nothing_and_the_last_page_of_one_written_is_zeros_past_its_end() {
    let mut db = made();
    commit(&mut db, |db| _ = db.put(b"t", b"old", &[0xAA; 3 * PAGE]).expect("a write is open"));
    commit(&mut db, |db| _ = db.delete(b"t", b"old").expect("a write is open"));
    for n in 0..4u8 {
        commit(&mut db, |db| _ = db.put(b"t", &[n], &[n; 10]).expect("a write is open"));
    }
    // Two of the old value's pages, free again now and the first the file has, which the commit's value takes.
    db.store_mut().write_spilled(PageNumber::new(1).expect("a page"), &[0xEE; 2 * PAGE]).expect("it is written");
    let before = db.store().file().bytes().to_vec();
    let value = vec![0xCC; PAGE + 300];
    commit(&mut db, |db| {
        db.put(b"t", b"k", &[0xBB; 2 * PAGE + 100]).expect("a write is open");
        db.put(b"t", b"k", &value).expect("a write is open");
        db.put(b"t", b"gone", &[0xDD; 2 * PAGE]).expect("a write is open");
        db.delete(b"t", b"gone").expect("a write is open");
    });
    let file = db.store().file().bytes().to_vec();
    assert_eq!(page_of(&file, 0xBB, 64), None, "a value put over is written");
    assert_eq!(page_of(&file, 0xDD, 64), None, "a value deleted is written");
    let first = page_of(&file, 0xCC, PAGE).expect("the value is written");
    let last = &file[(first + 1) * PAGE..(first + 2) * PAGE];
    assert!(last[..300].iter().all(|b| *b == 0xCC), "the value's last bytes");
    assert!(before[(first + 1) * PAGE..(first + 2) * PAGE].iter().all(|b| *b == 0xEE), "laid where bytes were planted");
    assert!(last[300..].iter().all(|b| *b == 0), "the last page is zeros past the value's end");
    db.forget();
    assert_eq!(db.get(At::Newest, b"t", b"k"), Ok(Some(value)));
}

/// A write that keeps more than it may in memory spills its trees to pages of its own, values too long for a cell
/// among them: those are written as a commit writes them, in the calls of the runs they lie in, and each reads back,
/// from the file, as the bytes put, in the write and once it is committed.
#[test]
#[cfg(debug_assertions)]
fn a_spill_writes_values_in_its_runs_and_each_reads_back_as_put() {
    let mut db = made();
    let long = |n: usize| n.is_multiple_of(100).then(|| bytes(n, 2 * PAGE + n));
    let (writes, runs) = (db.store().file().asked(hardwood_sim::Call::Write).0, db.runs_written().1);
    db.set_bound(16);
    db.begin().expect("no write is open");
    for n in 0..6_000usize {
        let key = format!("row/{n:06}").into_bytes();
        db.put(b"big", &key, &long(n).unwrap_or_else(|| vec![n as u8; 300])).expect("a write is open");
    }
    assert!(!db.spilled_pages().is_empty(), "the write spilled");
    let (spill_writes, spill_runs) =
        (db.store().file().asked(hardwood_sim::Call::Write).0 - writes, db.runs_written().1 - runs);
    assert_eq!(spill_writes as u64, spill_runs, "a spill asks the file a call for each run it counts");
    db.forget();
    for n in (0..6_000).step_by(100) {
        let key = format!("row/{n:06}").into_bytes();
        assert_eq!(db.get(At::Writing, b"big", &key), Ok(long(n)), "row {n} in the write");
    }
    db.commit().expect("it is committed");
    db.forget();
    for n in (0..6_000).step_by(100) {
        let key = format!("row/{n:06}").into_bytes();
        assert_eq!(db.get(At::Newest, b"big", &key), Ok(long(n)), "row {n} committed");
    }
}

/// A value appended to is written as a commit's values are (W3c): what of it is in memory and its head go out in the
/// calls of the runs they lie in, a call for each run the commit counts.
#[test]
#[cfg(debug_assertions)]
fn a_value_appended_to_goes_out_in_the_calls_of_its_runs() {
    let mut db = made();
    let mut value = bytes(1, 3 * PAGE + 300);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    for n in 2..6 {
        let (writes, runs) = (db.store().file().asked(hardwood_sim::Call::Write).0, db.runs_written().1);
        let more = bytes(n, n * PAGE + 7 * n);
        commit(&mut db, |db| assert_eq!(db.append(b"t", b"v", &more), Ok(true)));
        value.extend_from_slice(&more);
        let (writes, runs) =
            (db.store().file().asked(hardwood_sim::Call::Write).0 - writes, db.runs_written().1 - runs);
        assert_eq!(writes as u64, runs, "append {n}: a call for each run counted");
    }
    db.forget();
    assert_eq!(db.get(At::Newest, b"t", b"v"), Ok(Some(value)));
}
