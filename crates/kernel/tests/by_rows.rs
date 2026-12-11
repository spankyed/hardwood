//! A write that holds the leaves it changes as their pages' bytes comes to the file a write that holds them as rows
//! comes to, byte for byte at every commit, where neither spills and no key is long (W5; design.md, "What a written
//! tree is promised does not change, and the path of rows is its oracle"); and where both spill or keys are long, to
//! the same trees: a long key's rest stays where it lies on the one path and is written again on the other. A write by bytes weighs what
//! it holds by its buffers' pages and one by rows by its rows' bytes, so the two reach the bound at different puts and
//! spill at different times, and a spill places pages. The same commits are made both ways side by side: puts in place
//! and past a page, puts over, deletes down to nothing, values longer than a cell and than a record, values appended
//! to, a range taken out, marks rolled back to and let go, long keys, and puts of more than a write keeps in memory.
#![cfg(debug_assertions)]

use std::ops::Bound;

use hardwood_format::seq::Seq;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";

/// A draw of numbers from a seed, and whether it draws long keys.
struct Draw(u64, bool);

impl Draw {
    fn below(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % below
    }
}

fn row(draw: &mut Draw) -> Vec<u8> {
    let mut key = format!("row/{:05}", draw.below(3_000)).into_bytes();
    // A key now and then longer than a cell holds, which goes on elsewhere.
    if draw.1 && draw.below(10) == 0 {
        key.extend(std::iter::repeat_n(b'k', 600));
    }
    key
}

fn value(draw: &mut Draw, commit: u64) -> Vec<u8> {
    let len = match draw.below(40) {
        0 => 2_000 + draw.below(6_000),
        1 => 70_000 + draw.below(30_000),
        _ => 10 + draw.below(200),
    };
    vec![commit as u8; len as usize]
}

/// One commit's work, drawn: the same on either database given the same draw.
fn work<F: File>(db: &mut Db<F>, draw: &mut Draw, commit: u64) {
    db.begin().expect("no write is open");
    let mut marks = Vec::new();
    for _ in 0..draw.below(300) {
        match draw.below(100) {
            0..60 => drop(db.put(b"t", &row(draw), &value(draw, commit)).expect("a write is open")),
            60..85 => drop(db.delete(b"t", &row(draw)).expect("a write is open")),
            85..90 => drop(db.append(b"t", &row(draw), &value(draw, commit)).expect("a write is open")),
            90 => {
                let (from, to) = (row(draw), row(draw));
                let range = (Bound::Included(from.min(to.clone())), Bound::Excluded(to.max(row(draw))));
                db.delete_range(b"t", &range).expect("a write is open");
            }
            91..94 => marks.push(db.savepoint().expect("a write is open")),
            94..96 => {
                if let Some(mark) = marks.pop() {
                    db.rollback(mark).expect("it is a mark");
                }
            }
            96..98 => {
                if let Some(mark) = marks.pop() {
                    db.release(mark).expect("it is a mark");
                }
            }
            _ => {
                // More than a write keeps in memory: it spills, and is written as a commit is.
                for n in 0..3_000 {
                    db.put(b"big", format!("big/{n:05}").as_bytes(), &[commit as u8; 300]).expect("a write is open");
                }
            }
        }
    }
    db.commit().expect("it is committed");
}

/// The same commits by bytes and by rows, at a bound neither reaches and with no long key: at every commit the files
/// are the same.
#[test]
fn a_write_by_bytes_comes_to_the_file_a_write_by_rows_comes_to() {
    let mut by_bytes = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let mut by_rows = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    by_rows.write_by_rows(true);
    let (mut draw_bytes, mut draw_rows) = (Draw(41, false), Draw(41, false));
    let moved = by_bytes.bytes_moved();
    for commit in 1..=80 {
        work(&mut by_bytes, &mut draw_bytes, commit);
        work(&mut by_rows, &mut draw_rows, commit);
        assert!(by_bytes.store().file().bytes() == by_rows.store().file().bytes(), "commit {commit}: the files differ");
    }
    // It was held as bytes: what changes moved there is not what rows would.
    assert_ne!(by_bytes.bytes_moved(), moved, "nothing was changed as bytes");
}

/// The same commits by bytes and by rows, with a tenth of the keys long, at a bound both pass and at one neither
/// reaches: at every commit they hold the same rows, each a tree that verifies.
#[test]
fn a_write_by_bytes_that_spills_or_keeps_rests_comes_to_the_trees_a_write_by_rows_comes_to() {
    same_trees(Some(256));
    same_trees(None);
}

fn same_trees(bound: Option<usize>) {
    let mut by_bytes = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let mut by_rows = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    by_rows.write_by_rows(true);
    if let Some(bound) = bound {
        by_bytes.set_bound(bound);
        by_rows.set_bound(bound);
    }
    let (mut draw_bytes, mut draw_rows) = (Draw(43, true), Draw(43, true));
    let all = (Bound::Unbounded, Bound::Unbounded);
    let mut spilled = 0;
    for commit in 1..=40 {
        work(&mut by_bytes, &mut draw_bytes, commit);
        work(&mut by_rows, &mut draw_rows, commit);
        spilled += usize::from(by_bytes.store().file().bytes() != by_rows.store().file().bytes());
        for tree in [&b"t"[..], b"big"] {
            let rows = by_rows.scan(At::Newest, tree, &all, false, usize::MAX);
            assert!(
                by_bytes.scan(At::Newest, tree, &all, false, usize::MAX) == rows,
                "{bound:?}, commit {commit}: the trees differ"
            );
        }
        assert_eq!(by_bytes.verify(Seq::NONE), Ok(()), "{bound:?}, commit {commit}");
        assert_eq!(by_rows.verify(Seq::NONE), Ok(()), "{bound:?}, commit {commit}");
    }
    assert!(spilled > 0, "{bound:?}: the files were the same throughout");
}
