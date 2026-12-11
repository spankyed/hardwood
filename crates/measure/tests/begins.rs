//! What a snapshot asks of the allocator to begin and to end, counted (docs/track.md, R12). Nothing is timed.
//!
//! The allocator counts for the thread that asks, so a test here counts its own calls and no other's.
//!
//! The door is this crate's on a unix alone, as LMDB is (`Cargo.toml`), so these are a unix's tests.
#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fs;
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

const ROWS: u32 = 5_000;
const READS: u32 = 200;

fn key(n: u32) -> [u8; 8] {
    u64::from(n).to_be_bytes()
}

/// A snapshot begun at the commit the one before it read asks the allocator for nothing, to begin or to end; and a
/// row read in a snapshot of its own asks for what the same row asks for in a snapshot it shares, which is its
/// value. After a commit, the snapshot of it asks for its pages once, and the ones after for nothing.
#[test]
fn a_snapshot_begun_at_the_commit_the_one_before_it_read_allocates_nothing() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("begins");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the directory is made");
    let db = Db::open(&dir).expect("it opens");
    db.write(|tx| (0..ROWS).try_for_each(|n| tx.put(b"rows", &key(n), &[7; 100]).map(|_| ()))).expect("it commits");
    let every =
        |db: &Db| db.read(|snap| (0..ROWS).try_for_each(|n| snap.get(b"rows", &key(n)).map(|_| ()))).map(|_| ());
    for commit in 0..2_u8 {
        // Every row once, so that every page is kept; and its snapshot leaves its tree.
        every(&db).expect("it reads");
        let begun = asked(|| (0..READS).try_for_each(|_| db.read(|_| Ok::<(), Error>(())).map(|_| ())));
        assert_eq!(begun, 0, "{READS} snapshots begun and ended asked the allocator {begun} times (commit {commit})");
        let shared = asked(|| {
            db.read(|snap| (0..READS).try_for_each(|n| snap.get(b"rows", &key(n * 7)).map(|_| ()))).map(|_| ())
        });
        let own = asked(|| {
            (0..READS).try_for_each(|n| db.read(|snap| snap.get(b"rows", &key(n * 7)).map(|_| ())).map(|_| ()))
        });
        assert!(shared >= u64::from(READS), "a row read asks for its value: {shared} for {READS}");
        assert_eq!(own, shared, "{READS} rows, each in a snapshot of its own, and in one they share");
        // A commit, and the snapshot after it is of it: the tree left is of the commit before, and is not taken.
        let with = 8 + commit;
        db.write(|tx| tx.put(b"rows", &key(3), &[with; 100]).map(|_| ())).expect("it commits");
        let (got, _) = db.read(|snap| snap.get(b"rows", &key(3))).expect("it reads");
        assert_eq!(got, Some(vec![with; 100]));
    }
    drop(db);
    let _ = fs::remove_dir_all(&dir);
}
