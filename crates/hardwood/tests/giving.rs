//! Space given back to the system, over the real system (`docs/design.md`, Giving space back): free pages that end the
//! file are cut off it, and a holder that knew it longer grows it again as it writes; free pages that rows are kept after
//! are punched, and the system holds less of the file; and what is kept reads back through the door once it is opened.
//!
//! Through the kernel's hold, since the door gives back at a checkpoint, and what a commit frees waits for the checkpoint
//! after the next: here no checkpoint is taken, and what is freed is free at the next commit, but where checkpoints take
//! steps of the vacuum, which move rows past a hole into it until the file is cut short below them.

#![cfg(any(unix, windows))]

use std::ops::Bound;
use std::path::{Path, PathBuf};

use hardwood::Db;
use hardwood_format::file::Header;
use hardwood_kernel::commit::{GIVES_BACK, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::At;
use hardwood_sys::Directory;

const WHICH: [u8; 16] = *b"a database's own";
/// Rows of a large tree, two to a page, in writes of 300.
const ROWS: u16 = 2400;
const LARGE: u64 = ROWS as u64 / 2;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn fresh(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hardwood-giving-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn made(dir: &Path) -> Hold<Directory> {
    Hold::make(Directory::open(dir).expect("it opens"), Header::PAGE, WHICH, LEAST, 1).expect("it is made")
}

fn joined(dir: &Path) -> Hold<Directory> {
    Hold::join(Directory::open(dir).expect("it opens"), WHICH, LEAST, 1).expect("it joins")
}

fn large(hold: &mut Hold<Directory>, tree: &[u8], with: u8) {
    for from in (0..ROWS).step_by(300) {
        hold.transact(|db| {
            (from..from + 300).try_for_each(|key| db.put(tree, &key.to_be_bytes(), &[with; 1800]).map(|_| ()))
        })
        .expect("it is committed");
    }
}

fn kept(hold: &mut Hold<Directory>) {
    hold.transact(|db| (0..50u8).try_for_each(|key| db.put(b"kept", &[key], &[7; 300]).map(|_| ())))
        .expect("committed");
}

fn drop_tree(hold: &mut Hold<Directory>, tree: &[u8]) {
    hold.transact(|db| db.drop_tree(tree).map(|_| ())).expect("it is committed");
    // What the drop freed is free by the commit after it, nothing holding the commits before; and what that commit
    // stopped using, by the one after it.
    for _ in 0..2 {
        hold.transact(|db| db.put(b"kept", b"after", b"it").map(|_| ())).expect("it is committed");
    }
}

/// How many rows of `tree` read as [`large`] made them with `with`, and how many rows it has.
fn rows(hold: &mut Hold<Directory>, tree: &[u8], with: u8) -> (usize, usize) {
    let mut reader = hold.read().expect("it starts");
    // No tree is no rows.
    let rows = reader.read(|db| db.scan(At::Newest, tree, &ALL, false, usize::MAX)).unwrap_or_default();
    (rows.iter().filter(|(_, value)| value[..] == [with; 1800]).count(), rows.len())
}

fn len(dir: &Path) -> u64 {
    std::fs::metadata(dir.join("data")).expect("it is there").len()
}

/// The bytes the system holds for the data file: of what is punched, none.
#[cfg(unix)]
fn held(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(dir.join("data")).expect("it is there").blocks() * 512
}

/// What the door reads of the kept rows once it opens the database.
fn the_door_reads(dir: &Path) -> (usize, Option<Vec<u8>>) {
    let db = Db::open(dir).expect("it opens");
    let kept =
        (0..50u8).filter(|key| db.read(|snap| snap.get(b"kept", &[*key])).expect("read").0 == Some(vec![7; 300]));
    let count = kept.count();
    let after = db.read(|snap| snap.get(b"kept", b"after")).expect("read").0;
    (count, after)
}

/// The free pages that end the file are cut off it. Another holder that knew the file longer writes past where it was
/// cut, and grows it again: what it writes reads back, to the first holder too, and through the door once it is opened.
#[test]
fn the_free_pages_that_end_the_file_are_cut_off_it_and_a_write_grows_it_again() {
    let dir = fresh("cut");
    let mut hold = made(&dir);
    kept(&mut hold);
    large(&mut hold, b"a", 0xA1);
    let mut other = joined(&dir);
    assert_eq!(rows(&mut other, b"a", 0xA1), (ROWS.into(), ROWS.into()), "it knows the file as long as it was");
    drop_tree(&mut hold, b"a");
    let long = len(&dir);
    let given = hold.give_back(GIVES_BACK).expect("it gives back");
    let short = len(&dir);
    // The tree's pages lie where each of its writes found room: some end the file, and what else is free is punched.
    let page = u64::from(Header::PAGE);
    assert!(given >= LARGE && short + GIVES_BACK * page <= long, "{given}: {long} to {short}");
    assert!(given * page >= long - short);
    // More than the holes hold, so that the other grows the file past where it was cut.
    large(&mut other, b"b", 0xB1);
    large(&mut other, b"c", 0xC1);
    assert!(len(&dir) > short + LARGE * page);
    assert_eq!(rows(&mut hold, b"b", 0xB1), (ROWS.into(), ROWS.into()));
    assert_eq!(rows(&mut hold, b"c", 0xC1), (ROWS.into(), ROWS.into()));
    drop((hold, other));
    assert_eq!(the_door_reads(&dir), (50, Some(b"it".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The free pages rows are kept after are punched: the file is as long, the system holds less of it, and they are used
/// again as any free page is.
#[cfg(unix)]
#[test]
fn the_free_pages_rows_are_kept_after_are_punched() {
    let dir = fresh("punch");
    let mut hold = made(&dir);
    large(&mut hold, b"a", 0xA1);
    kept(&mut hold);
    drop_tree(&mut hold, b"a");
    let (long, before) = (len(&dir), held(&dir));
    let given = hold.give_back(GIVES_BACK).expect("it gives back");
    assert_eq!(len(&dir), long, "nothing that ends the file is free");
    if cfg!(any(target_os = "linux", target_os = "macos")) {
        assert!(given >= LARGE, "{given}");
        let after = held(&dir);
        assert!(after + LARGE * u64::from(Header::PAGE) <= before, "held {before}, then {after}");
    }
    large(&mut hold, b"b", 0xB1);
    assert_eq!(rows(&mut hold, b"b", 0xB1), (ROWS.into(), ROWS.into()));
    drop(hold);
    assert_eq!(the_door_reads(&dir), (50, Some(b"it".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The free pages that end the file are cut off where there are as many as are given back, and not where there is one
/// fewer.
#[test]
fn the_free_pages_that_end_the_file_are_cut_off_where_there_are_as_many_as_are_given_back() {
    let dir = fresh("least");
    let mut hold = made(&dir);
    kept(&mut hold);
    large(&mut hold, b"a", 0xA1);
    drop_tree(&mut hold, b"a");
    hold.catch_up().expect("it follows");
    let end = hold.tree().store().end();
    let tail = hold.tree().space().free().last().filter(|(first, pages)| first + pages == end);
    let (first, pages) = tail.expect("free pages end what was given out");
    let others: Vec<(u64, u64)> = hold.tree().space().free().filter(|extent| extent.0 != first).collect();
    let punched = |least: u64| others.iter().map(|(_, pages)| pages).filter(|pages| **pages >= least).sum::<u64>();
    let (page, long) = (u64::from(Header::PAGE), len(&dir));
    assert_eq!(hold.give_back(pages + 1), Ok(punched(pages + 1)), "one fewer than are given back");
    assert_eq!(len(&dir), long);
    // Cut off with what else the file had grown by past them, and counted with it.
    assert_eq!(hold.give_back(pages), Ok(long / page - first + punched(pages)));
    assert_eq!(len(&dir), first * page);
    drop(hold);
    assert_eq!(the_door_reads(&dir), (50, Some(b"it".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Rows written past a hole are moved into it by the steps of the vacuum checkpoints take, and a later checkpoint cuts
/// the file short below where they lay: every row reads as it did, and through the door once it is opened.
#[test]
fn checkpoints_move_rows_past_a_hole_into_it_and_cut_the_file_short() {
    let dir = fresh("vacuum");
    let mut hold = made(&dir);
    kept(&mut hold);
    large(&mut hold, b"a", 0xA1);
    hold.transact(|db| (0..300u16).try_for_each(|key| db.put(b"b", &key.to_be_bytes(), &[0xB1; 1800]).map(|_| ())))
        .expect("it is committed");
    drop_tree(&mut hold, b"a");
    let long = len(&dir);
    // Each step moves no more than MOVES pages, and what it stops using is given back at the checkpoint after the next.
    for _ in 0..24 {
        hold.transact(|db| db.put(b"kept", b"after", b"it").map(|_| ())).expect("it is committed");
        hold.checkpoint().expect("it is taken");
    }
    let page = u64::from(Header::PAGE);
    assert!(len(&dir) + LARGE * page <= long, "{long} to {}", len(&dir));
    let mut reader = hold.read().expect("it starts");
    let b = reader.read(|db| db.scan(At::Newest, b"b", &ALL, false, usize::MAX)).expect("it is read");
    assert!(b.len() == 300 && b.iter().all(|(_, value)| value[..] == [0xB1; 1800]));
    drop((reader, hold));
    assert_eq!(the_door_reads(&dir), (50, Some(b"it".to_vec())));
    let _ = std::fs::remove_dir_all(&dir);
}
