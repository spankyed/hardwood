//! What a scan, a count, a rank and a select ask of the allocator, counted (docs/track.md, R8). Nothing is timed.
//!
//! The allocator counts for the thread that asks, so a test here counts its own calls and no other's.
//!
//! The door is this crate's on a unix alone, as LMDB is (`Cargo.toml`), so these are a unix's tests.
#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
use std::ops::Bound;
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
