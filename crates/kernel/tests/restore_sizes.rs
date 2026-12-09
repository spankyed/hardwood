//! A restore at elmdb's sizes (hardwood#204): a hundred trees built aside inside one write and planted by its one
//! commit, one of them several load extents long. Nothing is leased while it loads, so the 64 entries a lock file has
//! are no bound on how many trees a restore plants; and what the write holds in memory while it loads does not grow
//! with the trees, since a load writes each leaf as it fills.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::lockfile::LEASES;
use hardwood_kernel::tree::{At, LOAD_EXTENT, Layout};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
/// How many trees elmdb's restore plants at most, as it said on hardwood#204.
const TREES: usize = 100;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// `count` rows of tree `tree`, with values of 1 to 60 bytes: about 40 bytes a row.
fn rows(tree: usize, count: u64) -> Rows {
    (0..count)
        .map(|n| (format!("key/{n:08}").into_bytes(), vec![(tree as u64 + n) as u8; 1 + (n * 7 + tree as u64) as usize % 60]))
        .collect()
}

fn read(hold: &mut Hold<Process>, tree: &[u8]) -> Rows {
    hold.catch_up().expect("it follows");
    let all = (Bound::Unbounded, Bound::Unbounded);
    hold.tree().scan(At::Newest, tree, &all, false, usize::MAX).expect("it is read").into_iter().collect()
}

/// The figure expected before it was read: a load holds its leaf being filled and one branch for each level above
/// it, and writes each as it fills, so the write holds a few pages however long the tree; and leases none.
const HELD_AT_MOST: usize = 16;

#[test]
fn a_restore_of_a_hundred_trees_one_several_extents_long_leases_nothing_and_holds_a_few_pages() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    // Another process, which sees the lock file's entries as any process does.
    let watcher = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let names: Vec<Vec<u8>> = (0..TREES).map(|n| format!("t{n:03}").into_bytes()).collect();
    for name in &names {
        hold.transact(|db| db.put(name, b"old", b"row").map(|_| ())).expect("it is committed");
    }
    // Tree 0 is the long one: rows enough for four load extents.
    let long = (4 * LOAD_EXTENT * u64::from(PAGE)).div_ceil(40);
    let given: Vec<Rows> = (0..TREES).map(|n| rows(n, if n == 0 { long } else { 50 + n as u64 })).collect();
    let (mut leased, mut held, mut rows_loaded) = (0, 0, 0u64);
    hold.transact(|db| {
        for (name, rows) in names.iter().zip(&given) {
            let mut load = db.load_inside(Layout::default())?;
            for (key, value) in rows {
                db.load_row(&mut load, key, value)?;
                rows_loaded += 1;
                if rows_loaded % 1_000 == 0 {
                    leased = leased.max(watcher.lock_file().leases().count());
                    held = held.max(db.held_pages());
                }
            }
            let planted = db.loaded(&mut load)?.expect("it has rows");
            db.drop_tree(name)?;
            db.plant(name, &planted)?;
            leased = leased.max(watcher.lock_file().leases().count());
            held = held.max(db.held_pages());
        }
        Ok(())
    })
    .expect("it is restored");
    eprintln!(
        "restore: {TREES} trees, {rows_loaded} rows, the longest {long} rows over {} pages: {leased} leased, {held} pages held at most",
        4 * LOAD_EXTENT
    );
    assert_eq!(leased, 0, "a load inside a write leases nothing, of the {LEASES} entries");
    assert!(held <= HELD_AT_MOST, "{held} pages held while it loads");
    for (name, rows) in names.iter().zip(&given) {
        assert!(read(&mut hold, name) == *rows, "{}", String::from_utf8_lossy(name));
    }
}
