//! What a load says it holds in memory (`Load::held`) is what it holds: the bytes given back when it is dropped, as
//! an allocator that counts them sees it. `restore_sizes.rs` (in the kernel's tests) holds `held` inside a band at
//! elmdb's sizes; this holds it to the byte, by a measure that reads none of the fields `held` sums.
//!
//! The allocator counts by thread, and a load is one thread's.
//!
//! A `Load` owns its rows (each key, and each value, copied in by `load_row`), the last key of the leaf before, what
//! each leaf it wrote is to its parent with that leaf's first key, and the extents it filled. What its parent says
//! of a leaf is held inline, nothing else it holds is on the heap, and none of it is shared: there is no `Rc` in it
//! and no buffer another owns, which a drop would leave alive and the equality would not see. So what dropping it
//! gives back is the whole of what it holds, and nothing it does not.

use hardwood_kernel::tree::{Db, LOAD_EXTENT, Layout, Load};
use hardwood_measure::heap::Counting;
use hardwood_sim::Sim;

#[global_allocator]
static HEAP: Counting = Counting;

const WHICH: [u8; 16] = *b"what a load held";
const PAGE: u32 = 4096;

/// Row `n` of the load: values of 1 to 60 bytes, as `restore_sizes.rs` has them, and every 997th a value over a
/// quarter of a page, which the load keeps with its row until it writes the leaf, and then puts in pages of its own.
fn row(n: u64) -> (Vec<u8>, Vec<u8>) {
    let len = if n % 997 == 996 { 1_500 } else { 1 + (n * 7) as usize % 60 };
    (format!("key/{n:08}").into_bytes(), vec![n as u8; len])
}

/// A load given its first `count` rows, inside a write of a database of its own; then dropped. What it said it held,
/// what dropping it gave back, and how many pages it had filled.
fn load_of(count: u64) -> (usize, usize, u64) {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("it is made");
    db.begin().expect("no write is open");
    let mut load: Load = db.load_inside(Layout::default()).expect("a write is open");
    for n in 0..count {
        let (key, value) = row(n);
        db.load_row(&mut load, &key, &value).expect("it is loaded");
    }
    let (held, pages) = (load.held(), load.pages());
    let before = HEAP.live();
    drop(load);
    let given_back = before.wrapping_sub(HEAP.live());
    db.abort().expect("the write is open");
    (held, given_back, pages)
}

#[test]
fn what_a_load_says_it_holds_is_what_dropping_it_gives_back() {
    // Rows enough for more than four load extents, at about forty bytes a row.
    let long = (4 * LOAD_EXTENT * u64::from(PAGE)).div_ceil(40) + 20_000;
    // From the first row, through the first leaves (a leaf holds about a hundred of these), a value of pages of its
    // own, and the first extent filled and the next given, to past four extents.
    let stops = [1, 2, 3, 5, 17, 60, 99, 100, 101, 102, 150, 997, 998, 1_000, 4_096, 26_000, 27_000, 60_000, long];
    let mut lines = Vec::new();
    let (mut none_written, mut many_extents) = (false, false);
    for count in stops {
        let (held, given_back, pages) = load_of(count);
        lines.push(format!("{count} rows: {held} held, {given_back} given back, {pages} pages"));
        assert_eq!(held, given_back, "{count} rows: what the load said it held, and what dropping it gave back");
        none_written |= pages == 0 && held > 0;
        many_extents |= pages > 3 * LOAD_EXTENT;
    }
    eprintln!("load held:\n  {}", lines.join("\n  "));
    assert!(none_written, "a stop before any leaf was written");
    assert!(many_extents, "a stop past three extents filled");
}
