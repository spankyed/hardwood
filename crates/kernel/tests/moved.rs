//! A put into a leaf a write holds as its page's bytes moves at most a page, however many rows the leaf has come to
//! hold in the write: past a page it is a run of buffers, and a change moves what is after its place in one of them
//! (W5; design.md, "A leaf whose cells no longer fit is cut at the commit, not at the change"). The same puts made of
//! rows move all the rows after each place. And the two come to the same file.
#![cfg(debug_assertions)]

use std::ops::Bound;

use hardwood_format::seq::Seq;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";

/// `count` rows of about 130 bytes put in no order into a tree made in the write, by bytes or by rows: what the puts
/// moved, all of them and the most one did; the pages the write holds once they are put; and the file once committed.
fn put(count: u32, by_rows: bool) -> ((u64, u64), usize, Vec<u8>) {
    put_as(count, by_rows, |n| n.wrapping_mul(2_654_435_761))
}

/// The same, each key `key(n)` for the `n`th put.
fn put_as(count: u32, by_rows: bool, key: impl Fn(u32) -> u32) -> ((u64, u64), usize, Vec<u8>) {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.write_by_rows(by_rows);
    db.begin().expect("no write is open");
    let before = db.bytes_moved();
    for n in 0..count {
        let key = key(n).to_be_bytes();
        db.put(b"t", &key, &[(n % 251) as u8; 122]).expect("it is put");
    }
    let moved = db.bytes_moved();
    let held = db.held_pages();
    let all = (Bound::Unbounded, Bound::Unbounded);
    assert_eq!(db.count(At::Writing, b"t", &all), Ok(u64::from(count)));
    db.commit().expect("it is committed");
    db.forget();
    assert_eq!(db.verify(Seq::NONE), Ok(()));
    ((moved.0 - before.0, moved.1), held, db.store().file().bytes().to_vec())
}

/// Expected before it was read, for rows of 130 bytes in pages of 4,096. By bytes: no put moves more than a page, and
/// one moves about 1,700 on average, half a buffer kept about 70% full and a buffer cut in two every 15 puts or so:
/// about 1.7 MB at 1,000 rows and 17 MB at 10,000. By rows, a row 64 bytes in memory: the `i`th put moves `i / 2` rows,
/// about `n² × 16` bytes in all, 16 MB at 1,000 and 1.6 GB at 10,000, and the last about `n × 64`. So at least five
/// times what bytes move at 1,000 and fifty at 10,000; and the files the same, byte for byte. What a write holds by
/// bytes is its buffers' pages, each kept half full or more by a cut that evens the two it makes: no more than twice
/// the pages its cells fill, 34 at 1,000 rows and 339 at 10,000.
#[test]
fn a_put_into_a_leaf_held_as_bytes_moves_at_most_a_page() {
    for (count, times) in [(1_000, 5), (10_000, 50)] {
        let ((bytes, most), held, by_bytes) = put(count, false);
        let ((rows, most_of_rows), held_as_rows, by_rows) = put(count, true);
        eprintln!("{count} rows: by bytes {bytes} moved, at most {most}; by rows {rows}, at most {most_of_rows}");
        eprintln!("{count} rows: {held} pages held by bytes, {held_as_rows} by rows");
        assert!(most <= 4096, "{count} rows: a put moved {most} bytes");
        // A buffer cut in two is cut evenly, so each holds half a page or about that: a run holds no more than twice
        // the pages its cells fill, a cell and its slot 139 bytes.
        let fill = (count as usize * 139).div_ceil(4096);
        assert!(held <= 2 * fill + 1, "{count} rows: {held} pages held, of cells that fill {fill}");
        assert!(rows >= times * bytes, "{count} rows: {rows} by rows, {bytes} by bytes");
        assert!(by_bytes == by_rows, "{count} rows: the files differ");
    }
}

/// A put into a leaf of 10 rows and into one of 200, each then committed: by bytes, the commit hashes no row of either
/// leaf, the leaf's hash carried and moved by the put, and the put moves no more than a page; by rows, the commit hashes
/// every row of the leaf, so 190 more for the larger (W5; `cost.commit-by-what-it-changed`). Expected before it was
/// read: by bytes the same count of rows hashed for both, and by rows the larger's count 190 above the smaller's.
#[test]
fn a_put_into_a_leaf_of_10_rows_and_into_one_of_200_hashes_the_same_rows() {
    let lifted = |rows: u32, by_rows: bool| {
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        db.write_by_rows(by_rows);
        db.begin().expect("no write is open");
        for n in 0..rows {
            db.put(b"t", &(2 * n).to_be_bytes(), b"value").expect("it is put");
        }
        db.commit().expect("it is committed");
        db.begin().expect("no write is open");
        let (before, moved) = (db.rows_lifted(), db.bytes_moved().0);
        db.put(b"t", &7u32.to_be_bytes(), b"value").expect("it is put");
        let moved = db.bytes_moved().0 - moved;
        db.commit().expect("it is committed");
        assert_eq!(db.verify(Seq::NONE), Ok(()));
        assert!(by_rows || moved <= 4096, "{rows} rows: {moved} bytes moved");
        db.rows_lifted() - before
    };
    let (small, large) = (lifted(10, false), lifted(200, false));
    assert_eq!(small, large, "by bytes, rows hashed into a leaf of 10 and one of 200");
    let (small, large) = (lifted(10, true), lifted(200, true));
    assert_eq!(large - small, 190, "by rows, rows hashed into a leaf of 10 and one of 200");
}

/// Rows put in descending order reach only the first buffer of the run, so each cut of it in two leaves the half after
/// it half full for good, as rows put in ascending order did before the last buffer was filled before the next was
/// begun. Counted, not changed: the commit cuts the run as one leaf, so the file is what rows make. Expected before it
/// was read: about twice the pages the cells fill, 68 at 1,000 rows and 678 at 10,000, and no put moving more than a
/// page; the files the same both ways. Read: 63 at 1,000 and 625 at 10,000. Held to the bound a cut that evens what it cuts keeps, no more
/// than twice the pages the cells fill.
#[test]
fn rows_put_in_descending_order_leave_the_run_half_full() {
    for count in [1_000, 10_000] {
        let ((bytes, most), held, by_bytes) = put_as(count, false, |n| u32::MAX - n);
        let (_, _, by_rows) = put_as(count, true, |n| u32::MAX - n);
        let fill = (count as usize * 139).div_ceil(4096);
        eprintln!(
            "{count} rows descending: {held} pages held, of cells that fill {fill}; {bytes} moved, at most {most}"
        );
        assert!(most <= 4096, "{count} rows: a put moved {most} bytes");
        assert!(held <= 2 * fill + 1, "{count} rows: {held} pages held, of cells that fill {fill}");
        assert!(by_bytes == by_rows, "{count} rows: the files differ");
    }
}
