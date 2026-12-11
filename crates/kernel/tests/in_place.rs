//! A read walks a page where the store has it (`docs/track.md`, R8): a scan, a count, a rank, a select and a summary
//! turn no page into rows, and answer what a list of the rows answers, over every kind of range, of a tree whose pages
//! have prefixes, keys that go on elsewhere and values that lie elsewhere. Inside a write, where what was changed is
//! in memory and the rest in its pages, they answer the same.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_format::journal::Op;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::{At, Db, Done, Field, Layout, Range};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const SUMMED: Layout =
    Layout { sum: Some(Field { at: 0, width: 8 }), least_and_greatest: Some(Field { at: 8, width: 8 }) };

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// The key of a row: every ninety-seventh goes on past what a cell holds of a key, and so lies in part elsewhere.
fn key(n: u32) -> Vec<u8> {
    let mut key = format!("row/{n:06}").into_bytes();
    if n.is_multiple_of(97) {
        key.extend([b'x'; 700]);
        key.extend(n.to_be_bytes());
    }
    key
}

/// The value of a row: the number its tree sums, the number it orders by, and for every fifty-third what makes it
/// too long for a cell, so that it lies elsewhere.
fn value(n: u32, with: u8) -> Vec<u8> {
    let mut value = (u64::from(n) * 3 + u64::from(with)).to_be_bytes().to_vec();
    value.extend((u64::from(n ^ 0x2a5) + u64::from(with)).to_be_bytes());
    value.extend(vec![with; if n.is_multiple_of(53) { 3_000 } else { 180 }]);
    value
}

fn field(value: &[u8], at: usize) -> u128 {
    value[at..at + 8].iter().fold(0, |number, byte| (number << 8) | u128::from(*byte))
}

fn within(range: &Range, key: &[u8]) -> bool {
    let after = match &range.0 {
        Bound::Included(start) => key >= start.as_slice(),
        Bound::Excluded(start) => key > start.as_slice(),
        Bound::Unbounded => true,
    };
    let before = match &range.1 {
        Bound::Included(end) => key <= end.as_slice(),
        Bound::Excluded(end) => key < end.as_slice(),
        Bound::Unbounded => true,
    };
    after && before
}

/// Keys to bound a range by: ones that are there, short and long, ones that are not, between two that are and before
/// and after them all, and no key at all.
fn probes() -> Vec<Vec<u8>> {
    let mut probes = vec![Vec::new(), b"a".to_vec(), b"row/".to_vec(), b"s".to_vec()];
    // 0 and 1,940 go on elsewhere; 3,001 is not there; 1,940 with its last byte off is a long key that is not there.
    for n in [0, 2, 400, 1_940, 2_000, 3_001, 5_998] {
        probes.push(key(n));
    }
    let mut near = key(1_940);
    *near.last_mut().expect("it is long") ^= 1;
    probes.push(near);
    probes.push(format!("row/{:06}", 1_940).into_bytes());
    probes
}

fn ranges() -> Vec<Range> {
    let mut bounds = vec![Bound::Unbounded];
    for probe in probes() {
        bounds.push(Bound::Included(probe.clone()));
        bounds.push(Bound::Excluded(probe));
    }
    bounds.iter().flat_map(|start| bounds.iter().map(|end| (start.clone(), end.clone()))).collect()
}

/// Every read of `db` at `at` answers what `rows` answers. How many reads it made.
fn answers_as(db: &mut Db<<Process as System>::File>, at: At, rows: &Rows) -> u64 {
    let mut reads = 0;
    for range in ranges() {
        let said = format!("{:?}", (&range.0, &range.1)).chars().take(120).collect::<String>();
        let held: Vec<(Vec<u8>, Vec<u8>)> = rows
            .iter()
            .filter(|(key, _)| within(&range, key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let forward = db.scan(at, b"t", &range, false, usize::MAX).expect("it is scanned");
        assert!(forward == held, "a scan of {said}: {} rows of {}", forward.len(), held.len());
        let mut backward = db.scan(at, b"t", &range, true, usize::MAX).expect("it is scanned");
        backward.reverse();
        assert!(backward == held, "a scan backward of {said}: {} rows of {}", backward.len(), held.len());
        for limit in [0, 1, 7] {
            let some = db.scan(at, b"t", &range, false, limit).expect("it is scanned");
            assert!(some[..] == held[..limit.min(held.len())], "the first {limit} of {said}");
            let last = db.scan(at, b"t", &range, true, limit).expect("it is scanned");
            let from_the_end: Vec<_> = held.iter().rev().take(limit).cloned().collect();
            assert!(last == from_the_end, "the last {limit} of {said}");
        }
        assert_eq!(db.count(at, b"t", &range).expect("it is counted"), held.len() as u64, "a count of {said}");
        let sum = held.iter().fold(0u128, |sum, (_, value)| sum.wrapping_add(field(value, 0)));
        assert_eq!(db.sum(at, b"t", &range).expect("it is summed"), sum, "a sum of {said}");
        let ordered = held.iter().map(|(_, value)| field(value, 8));
        let ends = ordered.clone().min().zip(ordered.max());
        assert_eq!(db.least_and_greatest(at, b"t", &range).expect("it is asked"), ends, "the ends of {said}");
        reads += 9;
    }
    for probe in probes() {
        let before = rows.keys().filter(|key| **key < probe).count() as u64;
        assert_eq!(db.rank(at, b"t", &probe).expect("it is ranked"), before, "the rank of {probe:?}");
        reads += 1;
    }
    // Every row by how many are before it, so the first and the last under every entry of every branch, and past
    // the last.
    let held: Vec<(&Vec<u8>, &Vec<u8>)> = rows.iter().collect();
    for n in (0..held.len() as u64 + 2).chain([u64::MAX]) {
        let row =
            usize::try_from(n).ok().and_then(|n| held.get(n)).map(|(key, value)| ((*key).clone(), (*value).clone()));
        assert!(db.select(at, b"t", n).expect("it is selected") == row, "the row with {n} before it");
        reads += 1;
    }
    // Every key there is and every one between two: a key a branch has as a separator is under that entry.
    for n in 0..6_000 {
        let key = key(n);
        assert!(db.get(at, b"t", &key).expect("it is read").as_ref() == rows.get(&key), "row {n}");
        reads += 1;
    }
    reads
}

/// A database of the rows of even number below 6,000, and what it holds.
fn made(machine: &Machine) -> (Hold<Process>, Rows) {
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let rows: Rows = (0..6_000).step_by(2).map(|n| (key(n), value(n, 1))).collect();
    writer
        .transact(|db| {
            db.create_tree(b"t", SUMMED)?;
            rows.iter().try_for_each(|(key, value)| db.put(b"t", key, value).map(|_| ()))
        })
        .expect("it is committed");
    (writer, rows)
}

#[test]
fn a_read_of_a_tree_in_its_pages_turns_no_page_into_rows_and_answers_as_its_rows_do() {
    let machine = Machine::new();
    let (_writer, rows) = made(&machine);
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    let before = reader.tree().pages_as_rows();
    let reads = answers_as(reader.tree(), At::Newest, &rows);
    let turned = reader.tree().pages_as_rows() - before;
    assert_eq!(turned, 0, "{turned} pages turned into rows by {reads} reads");
}

/// Inside a write, what it changed is in memory and what it did not is in its pages: a read at the write goes from the
/// one into the other, and what the pages' keys lie between is handed down to them.
#[test]
fn a_read_inside_a_write_answers_as_its_rows_do_and_turns_no_page_it_did_not_change_into_rows() {
    let machine = Machine::new();
    let (mut writer, mut rows) = made(&machine);
    writer
        .transact(|db| {
            // A row put over, one put between two, the long ones the ranges are bounded by put over and deleted, and
            // rows deleted at an end: a few leaves of the hundreds, each under a branch that is then in memory.
            for (n, with) in [(400, 2), (401, 2), (1_940, 2), (5_999, 2), (0, 2)] {
                db.put(b"t", &key(n), &value(n, with))?;
                rows.insert(key(n), value(n, with));
            }
            for n in [2, 2_000, 5_998, 3_880] {
                db.delete(b"t", &key(n))?;
                rows.remove(&key(n));
            }
            let before = db.pages_as_rows();
            let reads = answers_as(db, At::Writing, &rows);
            let turned = db.pages_as_rows() - before;
            assert_eq!(turned, 0, "{turned} pages turned into rows by {reads} reads inside a write");
            Ok(())
        })
        .expect("it is committed");
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    answers_as(reader.tree(), At::Newest, &rows);
}

/// A range that ends before the empty key holds nothing, and is answered from the root alone: the first entry of a
/// branch covers from no key at all, which is not before the range's end.
#[test]
fn a_range_that_ends_before_no_key_reads_the_root_and_nothing_under_it() {
    let machine = Machine::new();
    let (_writer, _) = made(&machine);
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    let none = (Bound::Unbounded, Bound::Excluded(Vec::new()));
    // The catalog and the tree's root, once: read by the first, kept for the rest.
    assert_eq!(reader.tree().count(At::Newest, b"t", &none).expect("it is counted"), 0);
    let before = reader.tree().store().pages_read();
    assert_eq!(reader.tree().count(At::Newest, b"t", &none).expect("it is counted"), 0);
    assert_eq!(reader.tree().scan(At::Newest, b"t", &none, false, 5).expect("it is scanned"), Vec::new());
    assert_eq!(reader.tree().scan(At::Newest, b"t", &none, true, 5).expect("it is scanned"), Vec::new());
    assert_eq!(reader.tree().sum(At::Newest, b"t", &none).expect("it is summed"), 0);
    let read = reader.tree().store().pages_read() - before;
    assert_eq!(read, 0, "{read} pages read for a range that holds nothing");
}

/// Every key there is, every key between two, and every beginning of each, as a range's start and as its end, taken in
/// and left out: a branch's separator is the shortest beginning of a key that is past the leaf before, so every
/// separator is among them, and a range that ends or begins exactly at one is counted and summed as its rows are.
#[test]
fn a_range_bounded_at_any_separator_is_counted_and_summed_as_its_rows_are() {
    let machine = Machine::new();
    let (_writer, rows) = made(&machine);
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    let keys: Vec<&Vec<u8>> = rows.keys().collect();
    // What the rows before each sum to.
    let mut sums = vec![0u128];
    for value in rows.values() {
        sums.push(sums[sums.len() - 1].wrapping_add(field(value, 0)));
    }
    let db = reader.tree();
    let before = db.pages_as_rows();
    for (nth, bound) in every_bound().iter().enumerate() {
        let below = keys.partition_point(|key| *key < bound);
        let through = keys.partition_point(|key| *key <= bound);
        let said = String::from_utf8_lossy(&bound[..bound.len().min(16)]).into_owned();
        for (range, from, to) in [
            ((Bound::Included(bound.clone()), Bound::Unbounded), below, keys.len()),
            ((Bound::Excluded(bound.clone()), Bound::Unbounded), through, keys.len()),
            ((Bound::Unbounded, Bound::Included(bound.clone())), 0, through),
            ((Bound::Unbounded, Bound::Excluded(bound.clone())), 0, below),
            ((Bound::Included(bound.clone()), Bound::Included(bound.clone())), below, through),
        ] {
            let ends = (matches!(range.0, Bound::Excluded(_)), matches!(range.1, Bound::Excluded(_)));
            let count = db.count(At::Newest, b"t", &range).expect("it is counted");
            assert_eq!(count, (to - from) as u64, "a count bounded at {said:?}, left out {ends:?}");
            let sum = db.sum(At::Newest, b"t", &range).expect("it is summed");
            assert_eq!(sum, sums[to].wrapping_sub(sums[from]), "a sum bounded at {said:?}, left out {ends:?}");
            if nth.is_multiple_of(16) {
                let ordered = rows.values().skip(from).take(to - from).map(|value| field(value, 8));
                let held = ordered.clone().min().zip(ordered.max());
                let ends = db.least_and_greatest(At::Newest, b"t", &range).expect("it is asked");
                assert_eq!(ends, held, "the least and the greatest bounded at {said:?}");
            }
        }
    }
    assert_eq!(db.pages_as_rows(), before, "a page was turned into rows");
}

/// The keys [`a_range_bounded_at_any_separator_is_counted_and_summed_as_its_rows_are`] bounds its ranges by.
fn every_bound() -> Vec<Vec<u8>> {
    let mut bounds: Vec<Vec<u8>> = Vec::new();
    for n in 0..6_000 {
        let key = key(n);
        bounds.extend((0..=key.len().min(12)).map(|len| key[..len].to_vec()));
        bounds.push(key);
    }
    bounds.sort();
    bounds.dedup();
    bounds
}

/// A range with one end, wherever that end is, is counted from one page at each level: the pages its end is in. At a
/// separator too, where the entry before ends and is not gone into, and the entry at it begins and is counted whole
/// or gone into alone. And a range of one key is one page at each level.
#[test]
fn a_range_with_one_end_is_counted_from_one_page_at_each_level() {
    let machine = Machine::new();
    let (_writer, rows) = made(&machine);
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    let db = reader.tree();
    let keys: Vec<&Vec<u8>> = rows.keys().collect();
    // How many keys a range holds, and how many pages are read to count it, or for its least and greatest, with
    // nothing kept.
    let read = |db: &mut Db<_>, range: &Range, summed: bool| {
        db.forget();
        let before = db.store().pages_read();
        let count = db.count(At::Newest, b"t", range).expect("it is counted");
        if summed {
            db.forget();
            let before = db.store().pages_read();
            db.least_and_greatest(At::Newest, b"t", range).expect("it is asked");
            return (count, db.store().pages_read() - before);
        }
        (count, db.store().pages_read() - before)
    };
    // What a read of nothing under the root reads: the catalog, and the root.
    let (_, least) = read(db, &(Bound::Unbounded, Bound::Excluded(Vec::new())), false);
    // The row past the last is none by what the catalog says of the tree, and the root is not read for it.
    db.forget();
    let before = db.store().pages_read();
    assert_eq!(db.select(At::Newest, b"t", keys.len() as u64).expect("it is selected"), None);
    let pages = db.store().pages_read() - before;
    assert_eq!(pages + 1, least, "{pages} pages read for the row past the last, {least} for a range of nothing");
    // The bounds a range from which on, and a range up to which, was counted without a leaf: where a leaf begins.
    let (mut most, mut whole, mut from, mut up_to) = (0, 0, Vec::new(), Vec::new());
    for (nth, bound) in every_bound().into_iter().enumerate() {
        let below = keys.partition_point(|key| **key < bound) as u64;
        let through = keys.partition_point(|key| **key <= bound) as u64;
        let all = keys.len() as u64;
        for (kind, (range, held)) in [
            ((Bound::Included(bound.clone()), Bound::Unbounded), all - below),
            ((Bound::Excluded(bound.clone()), Bound::Unbounded), all - through),
            ((Bound::Unbounded, Bound::Included(bound.clone())), through),
            ((Bound::Unbounded, Bound::Excluded(bound.clone())), below),
            ((Bound::Included(bound.clone()), Bound::Included(bound.clone())), through - below),
        ]
        .into_iter()
        .enumerate()
        {
            let (count, pages) = read(db, &range, false);
            match kind {
                0 if pages < least + 2 => from.push(nth),
                3 if pages < least + 2 => up_to.push(nth),
                // A key that is there is in a leaf, which is read to find it there.
                1 | 2 | 4 if through > below => assert_eq!(pages, least + 2, "kind {kind}"),
                _ => {}
            }
            assert_eq!(count, held);
            // Under the root, a branch and a leaf: the tree is of three levels.
            let said = String::from_utf8_lossy(&bound[..bound.len().min(16)]).into_owned();
            assert!(pages <= least + 2, "{pages} pages, {least} for nothing, for a range bounded at {said:?}");
            most = most.max(pages);
            // A long value in the leaf at the end is not read to be counted, and the least and the greatest are
            // asked of the same pages where no row of the leaf at the end is in the range.
            if count == 0 || pages < least + 2 {
                let (_, pages) = read(db, &range, true);
                assert!(pages <= least + 2, "{pages} pages for the ends of a range bounded at {said:?}");
                whole += u64::from(pages < least + 2);
            }
        }
    }
    assert_eq!(most, least + 2, "no range read a branch and a leaf: the tree is not of three levels");
    assert!(whole > 100, "{whole} ranges ended where a page begins, and read no leaf");
    // Where a leaf begins, what is before it is counted without it and what is from it on without the leaf before.
    assert!(from.len() > 100, "{} ranges began where a leaf does, and read no leaf", from.len());
    assert_eq!(from, up_to, "a range from where a leaf begins, and one up to there, did not both read no leaf");
}

/// A page all of whose keys are in the range is counted and summed by what its parent says of it, and not read: a
/// range of most of a tree of hundreds of leaves reads the pages its two ends are in, and those above them.
#[test]
fn a_count_and_a_sum_read_the_pages_a_range_s_ends_are_in_and_no_page_between() {
    let machine = Machine::new();
    let (_writer, rows) = made(&machine);
    let most = (Bound::Included(key(302)), Bound::Excluded(key(5_702)));
    let held = rows.keys().filter(|key| within(&most, key)).count() as u64;
    for summed in [false, true] {
        let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        reader.catch_up().expect("it follows");
        let db = reader.tree();
        // The catalog's pages, and the tree's root.
        db.count(At::Newest, b"t", &(Bound::Unbounded, Bound::Excluded(Vec::new()))).expect("it is counted");
        let before = db.store().pages_read();
        if summed {
            let sum = rows.iter().filter(|(key, _)| within(&most, key)).map(|(_, value)| field(value, 0)).sum::<u128>();
            assert_eq!(db.sum(At::Newest, b"t", &most).expect("it is summed"), sum);
        } else {
            assert_eq!(db.count(At::Newest, b"t", &most).expect("it is counted"), held);
        }
        let read = db.store().pages_read() - before;
        // A tree of three levels: under the root, a branch and a leaf at each end. A long value's own pages are not
        // read for a count, and one in the leaf at an end is for a sum.
        assert!(
            held > 2_500 && read <= if summed { 8 } else { 4 },
            "{read} pages read for {held} rows, summed {summed}"
        );
        assert!(read >= 4, "{read} pages read: the tree is not of three levels, or an end's pages were not read");
    }
}

/// A walk copies a leaf's prefix once for the leaf, and of each key only what its cell has after it (R14): every key
/// of this tree begins with the same forty-three bytes and ends in five of its own, so a walk of all of it copies no
/// more than five bytes a row and a key a page it read, where each row's whole key would be forty-eight a row; and it
/// copies a byte a row at least, since no two keys of a leaf are the same.
#[test]
fn a_walk_copies_a_leaf_s_prefix_once_and_of_each_key_what_its_cell_has_after_it() {
    const ROWS: u32 = 4_000;
    let shared = b"what every key of this tree begins with, 43";
    let key = |n: u32| [shared.as_slice(), format!("{n:05}").as_bytes()].concat();
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer
        .transact(|db| {
            db.create_tree(b"w", Layout::default())?;
            (0..ROWS).try_for_each(|n| db.put(b"w", &key(n), &[7; 16]).map(|_| ()))
        })
        .expect("it is committed");
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    reader.catch_up().expect("it follows");
    let whole: Range = (Bound::Unbounded, Bound::Unbounded);
    for backward in [false, true] {
        let db = reader.tree();
        let (bytes, pages) = (db.key_bytes_copied(), db.store().pages_read());
        let mut next = if backward { ROWS } else { 0 };
        db.scan_with(At::Newest, b"w", &whole, backward, &mut |found, _| {
            next -= u32::from(backward);
            assert_eq!(found, key(next).as_slice());
            next += u32::from(!backward);
            true
        })
        .expect("it is walked");
        assert_eq!(next, if backward { 0 } else { ROWS }, "every row was given");
        let (bytes, pages) = (db.key_bytes_copied() - bytes, db.store().pages_read() - pages);
        let most = u64::from(ROWS) * 5 + pages * 48;
        assert!(bytes <= most, "{bytes} bytes copied for {ROWS} keys read from {pages} pages: more than {most}");
        assert!(bytes >= u64::from(ROWS), "{bytes} bytes copied for {ROWS} keys");
    }
    // A walk that gives one row copies its leaf's prefix and what the row's cell has after it: the key's forty-eight
    // bytes, whatever the prefix is. One that gives the row after it too copies the second's part and no prefix again.
    let mut together = 0;
    for n in [0, 1, 1_999, 2_000, ROWS - 2] {
        for (rows, most) in [(1, 48), (2, 53)] {
            let db = reader.tree();
            let bytes = db.key_bytes_copied();
            let range: Range = (Bound::Included(key(n)), Bound::Included(key(n + rows - 1)));
            let mut given = 0;
            db.scan_with(At::Newest, b"w", &range, false, &mut |_, _| {
                given += 1;
                true
            })
            .expect("it is walked");
            let bytes = db.key_bytes_copied() - bytes;
            assert_eq!(given, rows);
            // Two rows may lie in two leaves, and then each is a key whole.
            assert!(
                bytes == 48 * u64::from(rows) || (rows == 2 && (49..=most).contains(&bytes)),
                "{bytes} bytes copied for {rows} rows from {n}"
            );
            together += u32::from(rows == 2 && bytes < 96);
        }
    }
    assert!(together >= 3, "of five pairs of rows, {together} lay in one leaf");
    // A row whose value lies in pages of its own is read apart from the rows that lie whole (R17), and its key is
    // counted as theirs are: walked alone, the forty-eight bytes of it.
    writer.transact(|db| db.put(b"w", &key(2_000), &[9; 3_000]).map(|_| ())).expect("it is committed");
    reader.catch_up().expect("it follows");
    let db = reader.tree();
    let bytes = db.key_bytes_copied();
    let range: Range = (Bound::Included(key(2_000)), Bound::Included(key(2_000)));
    let mut given = 0;
    db.scan_with(At::Newest, b"w", &range, false, &mut |found, value| {
        assert_eq!((found, value), (key(2_000).as_slice(), [9; 3_000].as_slice()));
        given += 1;
        true
    })
    .expect("it is walked");
    assert_eq!((given, db.key_bytes_copied() - bytes), (1, 48), "a row whose value lies elsewhere, walked alone");
}

/// A tree whose root says it holds a row more than its pages do: planted so by an operation written by hand, the
/// root of a tree built aside with one added to its count, which nothing holds to the pages under it. The row past
/// the last is then asked of a page that does not have it, a leaf where the tree is one leaf and a branch where it
/// is more, and the answer is none, as it is of a list of the rows. Every row that is there is answered.
#[test]
fn a_row_past_the_last_of_a_tree_whose_root_counts_one_more_is_none() {
    for rows in [5_u32, 2_000] {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut loading = hold.begin_load(Layout::default()).expect("the layout is sound");
        for n in 0..rows {
            hold.load(&mut loading, &key(n), &value(n, 1)).expect("it is loaded");
        }
        let planted = hold.loaded(&mut loading).expect("it is sealed").expect("it has rows");
        assert_eq!(planted.count(), u64::from(rows));
        let done = Done::Plant { tree: b"t".to_vec(), planted };
        let Op::Plant { tree, root, extents } = done.op() else { panic!("a plant is carried as one") };
        let more = Op::Plant { tree, root: hardwood_format::catalog::Entry { count: root.count + 1, ..root }, extents };
        hold.transact(|db| db.apply(&more)).expect("it is planted");
        let db = hold.tree();
        let turned = db.pages_as_rows();
        let mut listed: Vec<Vec<u8>> = (0..rows).map(key).collect();
        listed.sort();
        for (n, key) in listed.iter().enumerate() {
            let found = db.select(At::Newest, b"t", n as u64).expect("it is read");
            assert_eq!(found.map(|(key, _)| key).as_ref(), Some(key), "{rows} rows, the row with {n} before it");
        }
        assert_eq!(db.select(At::Newest, b"t", u64::from(rows)), Ok(None), "{rows} rows, the row the root counts");
        assert_eq!(db.select(At::Newest, b"t", u64::from(rows) + 1), Ok(None), "{rows} rows, past what it counts");
        assert_eq!(db.pages_as_rows(), turned, "{rows} rows: read in their pages");
    }
}
