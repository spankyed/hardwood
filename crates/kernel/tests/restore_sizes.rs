//! What a restore at elmdb's sizes holds in memory while it loads (hardwood#204): a hundred trees built inside one
//! write and planted by its one commit, one of them several load extents long. A load writes each leaf as it fills
//! and keeps only what each leaf is to its parent, so what it holds grows with its leaves, a small part of their
//! bytes, and the write's own trees hold nothing of it. That it leases nothing is held at the door, with every lease
//! taken through the write (`crates/hardwood/tests/loads.rs`).

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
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
        .map(|n| {
            (format!("key/{n:08}").into_bytes(), vec![(tree as u64 + n) as u8; 1 + (n * 7 + tree as u64) as usize % 60])
        })
        .collect()
}

fn read(hold: &mut Hold<Process>, tree: &[u8]) -> Rows {
    hold.catch_up().expect("it follows");
    let all = (Bound::Unbounded, Bound::Unbounded);
    hold.tree().scan(At::Newest, tree, &all, false, usize::MAX).expect("it is read").into_iter().collect()
}

/// The figures expected before they were read. A load keeps, for each leaf it wrote, its first key and what its parent
/// says of it, about 140 bytes, in a list that may have room for twice what it holds: at most 300 bytes a leaf. And
/// the rows of the leaf it is filling, at most 64 KiB with their keys. The write's trees hold none of it.
const HELD_A_LEAF_AT_MOST: usize = 300;
const HELD_BESIDE_AT_MOST: usize = 64 << 10;

#[test]
fn a_restore_of_a_hundred_trees_one_several_extents_long_holds_a_small_part_of_its_leaves_while_it_loads() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let names: Vec<Vec<u8>> = (0..TREES).map(|n| format!("t{n:03}").into_bytes()).collect();
    for name in &names {
        hold.transact(|db| db.put(name, b"old", b"row").map(|_| ())).expect("it is committed");
    }
    // Tree 0 is the long one: rows enough for four load extents.
    let long = (4 * LOAD_EXTENT * u64::from(PAGE)).div_ceil(40);
    let given: Vec<Rows> = (0..TREES).map(|n| rows(n, if n == 0 { long } else { 50 + n as u64 })).collect();
    // The most a load held, and the leaves it had written then; the most the write's trees held, in pages.
    let (mut most, mut leaves_then, mut write_held, mut rows_loaded) = (0, 0, 0, 0u64);
    hold.transact(|db| {
        for (name, rows) in names.iter().zip(&given) {
            let mut load = db.load_inside(Layout::default())?;
            // Before its first leaf is written, a load holds every row given, each with its key and its value in a
            // vector of its own: their bytes and at least 48 bytes a row more, and more with each row.
            let (mut given, mut before) = (0, 0);
            for (n, (key, value)) in rows.iter().enumerate() {
                db.load_row(&mut load, key, value)?;
                rows_loaded += 1;
                if load.pages() == 0 {
                    given += key.len() + value.len();
                    let held = load.held();
                    assert!(
                        held >= given + 48 * (n + 1) && held > before,
                        "{held} bytes for {} rows of {given}",
                        n + 1
                    );
                    before = held;
                }
                // Every thousand rows, and after the last, as the load is about to be done.
                if n % 1_000 == 999 || n + 1 == rows.len() {
                    let (held, leaves) = (load.held(), load.pages() as usize);
                    assert!(
                        held <= HELD_A_LEAF_AT_MOST * leaves + HELD_BESIDE_AT_MOST,
                        "{held} bytes, {leaves} leaves"
                    );
                    if held > most {
                        (most, leaves_then) = (held, leaves);
                    }
                    write_held = write_held.max(db.held_pages());
                }
            }
            let planted = db.loaded(&mut load)?.expect("it has rows");
            db.drop_tree(name)?;
            db.plant(name, &planted)?;
            write_held = write_held.max(db.held_pages());
        }
        Ok(())
    })
    .expect("it is restored");
    eprintln!(
        "restore: {TREES} trees, {rows_loaded} rows, the longest {long}: a load held {most} bytes at most, with {leaves_then} \
         leaves written, {} a leaf; the write's trees {write_held} pages",
        most / leaves_then.max(1)
    );
    assert!(leaves_then as u64 > 4 * LOAD_EXTENT, "the most was held by the longest, over four extents");
    assert!(most >= 100 * leaves_then, "what each leaf is to its parent is kept: {most} bytes, {leaves_then} leaves");
    assert_eq!(write_held, 0, "the write's trees hold nothing of a load");
    for (name, rows) in names.iter().zip(&given) {
        assert!(read(&mut hold, name) == *rows, "{}", String::from_utf8_lossy(name));
    }
}
