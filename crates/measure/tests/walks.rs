//! What a scan, a count, a rank and a select ask of the allocator, counted (docs/track.md, R8). Nothing is timed.
//!
//! The allocator counts for the thread that asks, so a test here counts its own calls and no other's.
//!
//! The door is this crate's on a unix alone, as LMDB is (`Cargo.toml`), so these are a unix's tests.
#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::ops::{Bound, ControlFlow};
use std::path::Path;

use hardwood::{Db, Error};

thread_local! {
    static ASKED: Cell<u64> = const { Cell::new(0) };
}

struct Counting;

// SAFETY: every call is passed to the system's allocator as it was given, and what it answers is answered.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ASKED.try_with(|asked| asked.set(asked.get() + 1));
        // SAFETY: the caller's layout, which it vouches for.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's pointer and layout, which it vouches for.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new: usize) -> *mut u8 {
        let _ = ASKED.try_with(|asked| asked.set(asked.get() + 1));
        // SAFETY: the caller's pointer, layout and size, which it vouches for.
        unsafe { System.realloc(ptr, layout, new) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// How many times this thread asked the allocator for memory while `counted` ran.
fn asked(counted: impl FnOnce() -> Result<(), Error>) -> u64 {
    let before = ASKED.with(Cell::get);
    counted().expect("it reads");
    ASKED.with(Cell::get) - before
}

const ROWS: u64 = 20_000;
const RANGE: u64 = 10_000;

fn key(n: u64) -> [u8; 32] {
    let mut key = *b"an index's entries/by a number/\0";
    key[24..].copy_from_slice(&n.to_be_bytes());
    key
}

/// A scan asks the allocator for the rows it answers, a key and a value each, and for the list it answers them in;
/// a count, a rank and a select ask it for what they are asked with and answer, and for nothing a row or a page of
/// the range: no page is turned into rows. Every page is kept before anything is counted, so none is copied.
#[test]
fn a_scan_allocates_what_it_answers_and_a_count_nothing_a_row() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("walks");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| (0..ROWS).try_for_each(|n| tx.put(b"index", &key(n), &n.to_be_bytes()).map(|_| ())))
        .expect("it commits");
    let range =
        |from: u64, rows: u64| (Bound::Included(key(from).to_vec()), Bound::Excluded(key(from + rows).to_vec()));
    let (most, few) = (range(5_000, RANGE), range(5_000, RANGE / 100));
    db.read(|snap| {
        // Every page of the tree once, so that each is kept.
        assert_eq!(snap.scan(b"index", &range(0, ROWS), false, usize::MAX)?.len() as u64, ROWS);
        let mut scanned = |range, rows: u64, backward| {
            let mut answered = 0;
            let asked = asked(|| snap.scan(b"index", range, backward, usize::MAX).map(|rows| answered = rows.len()));
            assert_eq!(answered as u64, rows);
            asked
        };
        for backward in [false, true] {
            for (range, rows) in [(&most, RANGE), (&few, RANGE / 100)] {
                // A key and a value a row, the list as it grows, and the key each row's is put together in.
                let asked = scanned(range, rows, backward);
                assert!(asked >= 2 * rows, "{asked} for {rows} rows: a row answered is a key and a value");
                assert!(asked <= 2 * rows + 24, "a scan of {rows} rows asked the allocator {asked} times");
            }
        }
        let mut counted = 0;
        let asked_most = asked(|| snap.count_in(b"index", &most).map(|count| counted = count));
        assert_eq!((counted, asked_most), (RANGE, 0), "a count of {RANGE} rows, and what it asked the allocator");
        let asked_few = asked(|| snap.count_in(b"index", &few).map(|count| counted = count));
        assert_eq!((counted, asked_few), (RANGE / 100, 0), "a count of a hundred rows, and what it asked");
        // The key it is asked with, as the end of a range.
        let ranked = asked(|| snap.rank(b"index", &key(7_777)).map(|rank| assert_eq!(rank, 7_777)));
        assert!(ranked <= 1, "a rank asked the allocator {ranked} times");
        // The key and the value it answers, and the key put together.
        let selected =
            asked(|| snap.select(b"index", 7_777).map(|row| assert_eq!(row.expect("it is there").0, key(7_777))));
        assert!(selected <= 3, "a select asked the allocator {selected} times");
        Ok::<(), Error>(())
    })
    .expect("it reads");
    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

/// A row given to a closure where it lies asks the allocator for nothing: a get of a value in its leaf, found or
/// not, and each row of a scan, which asks once for the whole scan, for where each key is put together. A
/// value that lies in pages of its own is put together once for the call, which is one ask.
#[test]
fn a_row_given_to_a_closure_where_it_lies_asks_the_allocator_for_nothing() {
    const LONG: u64 = 40;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("walks-by-closure");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| {
        (0..ROWS).try_for_each(|n| tx.put(b"index", &key(n), &n.to_be_bytes()).map(|_| ()))?;
        (0..LONG).try_for_each(|n| tx.put(b"long", &key(n), &vec![n as u8; 6_000]).map(|_| ()))
    })
    .expect("it commits");
    let range =
        |from: u64, rows: u64| (Bound::Included(key(from).to_vec()), Bound::Excluded(key(from + rows).to_vec()));
    let (most, long) = (range(5_000, RANGE), range(0, LONG));
    db.read(|snap| {
        // Every page of the trees once, so that each is kept.
        assert_eq!(snap.scan(b"index", &range(0, ROWS), false, usize::MAX)?.len() as u64, ROWS);
        assert_eq!(snap.scan(b"long", &range(0, LONG), false, usize::MAX)?.len() as u64, LONG);
        let mut sum = 0;
        let got = asked(|| {
            (0..1_000).try_for_each(|n| {
                let found = snap.get_with(b"index", &key(n * 13), |value| sum += u64::from(value[7]))?;
                assert!(found.is_some(), "row {}", n * 13);
                assert!(snap.get_with(b"index", &key(ROWS + n), |_| ())?.is_none());
                Ok(())
            })
        });
        assert_eq!(
            (got, sum),
            (0, (0..1_000).map(|n| (n * 13) % 256).sum()),
            "2,000 gets by closure, and what they read"
        );
        for reverse in [false, true] {
            let mut rows = 0;
            let scanned = asked(|| {
                let broke = snap.scan_with(b"index", &most, reverse, |key, value| {
                    assert_eq!(key[24..], *value);
                    rows += 1;
                    ControlFlow::<()>::Continue(())
                })?;
                assert!(broke.is_none());
                Ok(())
            });
            assert_eq!(rows, RANGE);
            assert_eq!(scanned, 1, "a scan of {RANGE} rows by closure, and what it asked the allocator");
        }
        // A scan that breaks answers what it broke with, and is given no row after.
        let mut given = 0;
        let third = snap.scan_with(b"index", &most, false, |_, value| {
            given += 1;
            if given == 3 { ControlFlow::Break(value[7]) } else { ControlFlow::Continue(()) }
        })?;
        assert_eq!((third, given), (Some((5_002 % 256) as u8), 3));
        // A value in pages of its own: one ask a row, and the bytes are the value's.
        let got = asked(|| {
            (0..LONG).try_for_each(|n| {
                let whole = snap.get_with(b"long", &key(n), |value| {
                    value.len() == 6_000 && value.iter().all(|byte| *byte == n as u8)
                })?;
                assert_eq!(whole, Some(true), "row {n}");
                Ok(())
            })
        });
        assert_eq!(got, LONG, "{LONG} values in pages of their own, got by closure");
        let mut rows = 0;
        let scanned = asked(|| {
            snap.scan_with(b"long", &long, false, |_, value| {
                rows += u64::from(value.len() == 6_000);
                ControlFlow::<()>::Continue(())
            })
            .map(|_| ())
        });
        assert_eq!(rows, LONG);
        assert_eq!(scanned, LONG + 1, "{LONG} long rows scanned by closure, and what it asked the allocator");
        Ok::<(), Error>(())
    })
    .expect("it reads");
    drop(db);
    let _ = fs::remove_dir_all(&dir);
}

/// A walk of more leaves than a reader keeps asks the allocator for no page (R16): the leaves were held whole by a
/// walk before, and each is read into bytes the reader has. So a scan by closure asks once, whatever its leaves
/// are, where it asked once a leaf, and a get of a row of such a tree by closure asks for nothing.
#[test]
fn a_walk_of_more_leaves_than_are_kept_asks_the_allocator_for_no_page() {
    const WIDE: u64 = 100_000;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("walks-wide");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| (0..WIDE).try_for_each(|n| tx.put(b"index", &key(n), &n.to_be_bytes()).map(|_| ())))
        .expect("it commits");
    let walk = |snap: &mut hardwood::Snap<'_>, reverse: bool| {
        let mut rows = 0;
        let asked = asked(|| {
            snap.scan_with(b"index", &(Bound::Unbounded, Bound::Unbounded), reverse, |key, value| {
                assert_eq!(key[24..], *value);
                rows += 1;
                ControlFlow::<()>::Continue(())
            })
            .map(|_| ())
        });
        assert_eq!(rows, WIDE);
        asked
    };
    db.read(|snap| {
        // Every leaf read whole once, summed and held: a page asked for each, some four hundred.
        let first = walk(snap, false);
        assert!(first > 300, "{first} asks by the walk that first reads {WIDE} rows' leaves");
        // The bytes a leaf is read into are asked for once, by the first walk that reads one so, and the branches
        // the first walk's leaves pushed out of what is kept are read again, a page each.
        let second = walk(snap, false);
        assert!(second <= 16, "a walk of leaves held asked the allocator {second} times");
        for reverse in [false, true] {
            assert_eq!(walk(snap, reverse), 1, "a walk of leaves held, backward: {reverse}");
        }
        // Gets from leaf to leaf, each by parts: once the branches over them are kept, nothing is asked for.
        let mut gets = || {
            let mut sum = 0;
            let got = asked(|| {
                (0..1_000).try_for_each(|n| {
                    let row = (n * 7_919 + 13) % WIDE;
                    let found = snap.get_with(b"index", &key(row), |value| sum += u64::from(value[7]))?;
                    assert!(found.is_some(), "row {row}");
                    Ok(())
                })
            });
            (got, sum)
        };
        let (first, sum) = gets();
        assert!(first <= 16, "1,000 gets by closure asked the allocator {first} times");
        assert_eq!(gets(), (0, sum), "1,000 gets by closure, again");
        assert_eq!(sum, (0..1_000).map(|n| ((n * 7_919 + 13) % WIDE) % 256).sum::<u64>());
        Ok::<(), Error>(())
    })
    .expect("it reads");
    drop(db);
    let _ = fs::remove_dir_all(&dir);
}
