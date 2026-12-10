//! What a build that checks itself holds the count of a commit's pages from its cuts to, and that it only looks: the
//! count of every page built whole, made with the store kept quiet, asks the system for nothing that the build that
//! does not check itself would not ask, and is made for most commits.
#![cfg(debug_assertions)]

use hardwood_kernel::system::Fault;
use hardwood_kernel::tree::{Db, Wholes};
use hardwood_sim::{Asked, Sim};

const WHICH: [u8; 16] = *b"a database's own";

/// Everything asked of the file, in order, and whether each was done.
type Calls = Vec<(Asked, Result<(), Fault>)>;

/// A draw of numbers from a seed.
struct Draw(u64);

impl Draw {
    fn below(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % below
    }
}

/// Commits that put, put over, delete one at a time and by range, and grow and drop a tree, keeping `keeps` pages in
/// memory and counting each commit whole or not: everything asked of the file, in order, and what the counts were.
fn drive(keeps: usize, whole: bool) -> (Calls, Wholes) {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.keep_pages(keeps);
    db.count_whole(whole);
    let mut draw = Draw(11);
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    for commit in 0..120u64 {
        db.begin().expect("no write is open");
        let base = draw.below(3_000);
        for n in 0..draw.below(400) {
            db.put(b"t", &row(base + n), &vec![commit as u8; 60 + draw.below(240) as usize]).expect("a write is open");
        }
        for _ in 0..draw.below(300) {
            db.delete(b"t", &row(draw.below(3_000))).expect("a write is open");
        }
        match draw.below(6) {
            0 => (0..1_200).for_each(|n| _ = db.put(b"big", &row(n), &[commit as u8; 200]).expect("a write is open")),
            1 => _ = db.drop_tree(b"big").expect("a write is open"),
            2 => {
                let from = row(base);
                let to = row(base + draw.below(600));
                _ = db.delete_range(b"t", &(std::ops::Bound::Included(from), std::ops::Bound::Excluded(to)));
            }
            _ => {}
        }
        db.commit().expect("it is committed");
    }
    (db.store().file().log(), db.wholes())
}

#[test]
fn counting_each_commit_whole_asks_the_system_for_nothing_more() {
    for keeps in [256, 0] {
        let (with, wholes) = drive(keeps, true);
        let (without, none) = drive(keeps, false);
        assert_eq!(none.compared + none.skipped, 0, "keeping {keeps}");
        assert!(wholes.compared + wholes.skipped == 120, "keeping {keeps}: {wholes:?}");
        assert!(with == without, "keeping {keeps}: the calls differ, {} against {}", with.len(), without.len());
    }
}

#[test]
fn most_commits_are_counted_whole_and_one_that_needs_the_file_is_not() {
    let (_, kept) = drive(256, true);
    assert!(kept.compared >= 110 && kept.skipped * 20 <= kept.compared, "{kept:?}");
    // With little kept, the whole count needs pages the count from the cuts read and let go of again.
    let (_, short) = drive(0, true);
    assert!(short.skipped > 0, "{short:?}");
    eprintln!("whole: keeping 256, {kept:?}; keeping none, {short:?}");
}
