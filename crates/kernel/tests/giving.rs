//! Giving space back to the system (`docs/design.md`, Giving space back): free pages as many as are given back read as
//! zeros after and nothing else changes; what waits, and what is leased, is kept; a hole is punched through a lease, so
//! that a commit made as it is punched is given none of it; and a checkpoint gives back.
//!
//! The simulated file punches a hole and cuts a file short as a crash may leave them (`crates/sim`); the real system's
//! are checked in `crates/hardwood/tests/giving.rs`.

mod between;

use std::cell::RefCell;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{GIVES_BACK, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u64 = 4096;
/// Rows of a large tree, two to a leaf: more pages than a checkpoint gives back.
const ROWS: u16 = 600;
/// The fewest pages a large tree has.
const LARGE: u64 = ROWS as u64 / 2;

fn made(machine: &Machine) -> Hold<Process> {
    Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made")
}

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins")
}

fn put(hold: &mut Hold<Process>, key: u8, with: u8, size: usize) -> Seq {
    hold.transact(|db| db.put(b"t", &[key], &vec![with; size]).map(|_| ())).expect("it is committed").0
}

/// A tree of [`ROWS`] rows, each of 1800 bytes of `with`.
fn large(hold: &mut Hold<Process>, tree: &[u8], with: u8) -> Seq {
    let (seq, ()) = hold
        .transact(|db| (0..ROWS).try_for_each(|key| db.put(tree, &key.to_be_bytes(), &[with; 1800]).map(|_| ())))
        .expect("it is committed");
    seq
}

fn drop_tree(hold: &mut Hold<Process>, tree: &[u8]) -> Seq {
    hold.transact(|db| db.drop_tree(tree).map(|_| ())).expect("it is committed").0
}

/// Whether a tree reads as [`large`] made it, through a reader of `hold`'s newest commit.
fn whole(hold: &mut Hold<Process>, tree: &[u8], with: u8) -> bool {
    let mut reader = hold.read().expect("it starts");
    is_large(&mut reader, tree, with)
}

fn is_large(reader: &mut hardwood_kernel::commit::Reader<Process>, tree: &[u8], with: u8) -> bool {
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let rows = reader.read(|db| db.scan(At::Newest, tree, &all, false, usize::MAX)).expect("it is read");
    rows.len() == usize::from(ROWS) && rows.iter().all(|(_, value)| value[..] == [with; 1800])
}

fn data(machine: &Machine) -> Vec<u8> {
    machine.bytes(Name::Data).expect("it is there")
}

/// The free extents of the newest commit.
fn free(hold: &mut Hold<Process>) -> Vec<(u64, u64)> {
    hold.catch_up().expect("it follows");
    hold.tree().space().free_and_out()
}

/// Whether every page of an extent reads as zeros.
fn zeros(bytes: &[u8], (first, pages): (u64, u64)) -> bool {
    bytes[(first * PAGE) as usize..((first + pages) * PAGE) as usize].iter().all(|byte| *byte == 0)
}

/// A database with two large values and rows around them, the first value then deleted: its pages are free once the
/// commit after the delete is made, since nothing holds the commits before.
fn with_a_large_value_freed(machine: &Machine) -> Hold<Process> {
    let mut hold = made(machine);
    for key in 0..20 {
        put(&mut hold, key, 1, 600);
    }
    large(&mut hold, b"a", 0xA1);
    large(&mut hold, b"b", 0xA2);
    put(&mut hold, 20, 1, 600);
    drop_tree(&mut hold, b"a");
    put(&mut hold, 21, 1, 600);
    hold
}

/// The free extents as long as `least`, as far as the file goes, and not what is leased: what is given back.
fn as_long(hold: &mut Hold<Process>, machine: &Machine, least: u64) -> Vec<(u64, u64)> {
    let file = data(machine).len() as u64 / PAGE;
    hold.catch_up().expect("it follows");
    let free: Vec<(u64, u64)> = hold.tree().space().free().collect();
    free.into_iter()
        .map(|(first, pages)| (first, pages.min(file.saturating_sub(first))))
        .filter(|(_, pages)| *pages >= least)
        .collect()
}

#[test]
fn free_pages_as_many_as_are_given_back_read_as_zeros_and_nothing_else_changes() {
    let machine = Machine::new();
    let mut hold = with_a_large_value_freed(&machine);
    let given = as_long(&mut hold, &machine, GIVES_BACK);
    assert!(given.iter().map(|(_, pages)| pages).sum::<u64>() >= LARGE, "{given:?}");
    let before = data(&machine);
    assert!(given.iter().any(|extent| !zeros(&before, *extent)), "what was in them is there before");
    let pages: u64 = given.iter().map(|(_, pages)| pages).sum();
    assert_eq!(hold.give_back(GIVES_BACK), Ok(pages));
    let after = data(&machine);
    assert_eq!(after.len(), before.len(), "the simulated file is cut short by nothing");
    for page in 0..after.len() as u64 / PAGE {
        let range = (page * PAGE) as usize..((page + 1) * PAGE) as usize;
        let punched = given.iter().any(|(first, pages)| (*first..first + pages).contains(&page));
        assert!(if punched { zeros(&after, (page, 1)) } else { after[range.clone()] == before[range] }, "page {page}");
    }
    assert_eq!(hold.lock_file().leases().count(), 0, "every lease it punched through is ended");
    assert!(whole(&mut hold, b"b", 0xA2));
    // What was given back is free still, and used again.
    assert_eq!(free(&mut hold), {
        let mut again = with_a_large_value_freed(&Machine::new());
        free(&mut again)
    });
    large(&mut hold, b"c", 0xA3);
    assert!(whole(&mut hold, b"c", 0xA3) && whole(&mut hold, b"b", 0xA2));
}

#[test]
fn fewer_free_pages_together_than_are_given_back_are_left_as_they_are() {
    let machine = Machine::new();
    let mut hold = with_a_large_value_freed(&machine);
    let longest = free(&mut hold).into_iter().map(|(_, pages)| pages).max().expect("something is free");
    let before = data(&machine);
    assert_eq!(hold.give_back(longest + 1), Ok(0));
    assert_eq!(data(&machine), before);
    assert_eq!(hold.give_back(longest), Ok(longest));
}

/// Pages a reader holds wait, and are given back once it lets them go and they are free.
#[test]
fn what_waits_is_not_given_back_until_nothing_holds_it() {
    let machine = Machine::new();
    let mut hold = made(&machine);
    large(&mut hold, b"a", 0xA1);
    let mut reader = hold.read().expect("it starts");
    drop_tree(&mut hold, b"a");
    for key in 0..4 {
        put(&mut hold, key, 1, 600);
    }
    let pages = |free: &[(u64, u64)]| free.iter().map(|(_, pages)| pages).sum::<u64>();
    let free_then = pages(&free(&mut hold));
    hold.give_back(1).expect("it gives back");
    assert!(is_large(&mut reader, b"a", 0xA1), "what the reader holds is not punched");
    drop(reader);
    put(&mut hold, 9, 1, 600);
    let free_now = as_long(&mut hold, &machine, GIVES_BACK);
    assert!(pages(&free(&mut hold)) >= free_then + LARGE, "what the reader held is free now");
    let before = data(&machine);
    assert!(free_now.iter().any(|extent| !zeros(&before, *extent)));
    hold.give_back(GIVES_BACK).expect("it gives back");
    let after = data(&machine);
    assert!(free_now.iter().all(|extent| zeros(&after, *extent)));
}

/// What this process or another leases of a free extent is filled outside the lock, and kept: the rest of the extent is
/// given back.
#[test]
fn what_is_leased_is_not_given_back() {
    let machine = Machine::new();
    let mut hold = with_a_large_value_freed(&machine);
    let mut other = joined(&machine);
    let mine = hold.lease(100).expect("it is leased");
    let theirs = other.lease(100).expect("it is leased");
    hold.fill(&mine, 0, &vec![0xB1; 100 * PAGE as usize]).expect("it is filled");
    other.fill(&theirs, 0, &vec![0xB2; 100 * PAGE as usize]).expect("it is filled");
    let given = as_long(&mut hold, &machine, GIVES_BACK);
    hold.give_back(GIVES_BACK).expect("it gives back");
    let after = data(&machine);
    for (lease, with) in [(&mine, 0xB1), (&theirs, 0xB2)] {
        let at = (lease.first().get() * PAGE) as usize;
        assert!(after[at..at + 100 * PAGE as usize].iter().all(|byte| *byte == with), "{lease:?}");
    }
    assert!(given.iter().all(|extent| zeros(&after, *extent)));
    assert_eq!(hold.lock_file().leases().count(), 2, "the leases it punched through are ended, and none other");
}

/// Another process commits between any two of the calls of one giving back: what it commits is given none of what is
/// punched, and reads back whole.
#[test]
fn a_commit_made_as_a_hole_is_punched_is_given_none_of_it() {
    let (mut calls, mut holes) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE as u32, WHICH, LEAST, 1).expect("it is made");
        for key in 0..20 {
            put(&mut hold, key, 1, 600);
        }
        // Two values freed, each with one kept after it: two holes inside the file, punched one after the other and
        // not cut off its end, so that a commit is tried between the two punches too.
        large(&mut hold, b"a", 0xA1);
        large(&mut hold, b"b", 0xA2);
        large(&mut hold, b"d", 0xA4);
        large(&mut hold, b"e", 0xA5);
        put(&mut hold, 20, 1, 600);
        drop_tree(&mut hold, b"a");
        drop_tree(&mut hold, b"d");
        put(&mut hold, 21, 1, 600);
        holes = as_long(&mut hold, &machine, GIVES_BACK).len();
        assert!(holes >= 2, "two holes are punched");
        let other = Rc::new(RefCell::new(joined(&machine)));
        let (by, committed) = (Rc::clone(&other), Rc::new(std::cell::Cell::new(false)));
        let said = Rc::clone(&committed);
        let mut answered = None;
        let more = between::between(
            me,
            call,
            move || {
                let mut by = by.borrow_mut();
                // Where the giving process holds the writer lock, the commit would wait for it.
                if !by.system().lock(Lock::Writer, How::Exclusive, false).expect("it is asked") {
                    return;
                }
                by.system().unlock(Lock::Writer).expect("it is let go");
                large(&mut by, b"c", 0xC1);
                said.set(true);
            },
            || answered = Some(hold.give_back(GIVES_BACK)),
        );
        assert!(matches!(answered, Some(Ok(_))), "call {call}: {answered:?}");
        if committed.get() {
            assert!(whole(&mut other.borrow_mut(), b"c", 0xC1) && whole(&mut hold, b"c", 0xC1), "call {call}");
            calls += 1;
        }
        if !more {
            break;
        }
    }
    // A commit is made after the turn that leases the holes, and after each one is punched.
    assert!(calls > holes, "{calls} commits made between the calls of giving back {holes} holes");
}

/// A checkpoint gives back what is free once it is published; one that does not wait for the writer lock cuts the file
/// short and punches nothing, since ending the lease of a hole would wait.
#[test]
fn a_checkpoint_gives_back_and_one_that_does_not_wait_punches_nothing() {
    let machine = Machine::new();
    let mut hold = with_a_large_value_freed(&machine);
    let given = as_long(&mut hold, &machine, GIVES_BACK);
    let before = data(&machine);
    assert!(hold.checkpoint_unless_writing().expect("it is taken").is_some());
    assert!(given.iter().all(|extent| zeros(&data(&machine), *extent) == zeros(&before, *extent)));
    // What the commit takes of it is not free when the checkpoint gives back.
    put(&mut hold, 22, 1, 600);
    let given = as_long(&mut hold, &machine, GIVES_BACK);
    assert!(!given.is_empty());
    hold.checkpoint().expect("it is taken");
    assert!(given.iter().all(|extent| zeros(&data(&machine), *extent)));
}

/// A checkpoint that does not wait never waits for the writer lock, whichever of its calls another process takes it
/// before.
#[test]
fn a_checkpoint_that_does_not_wait_never_waits_whenever_another_takes_the_lock() {
    let mut calls = 0;
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE as u32, WHICH, LEAST, 1).expect("it is made");
        for key in 0..20u8 {
            put(&mut hold, key, 1, 600);
        }
        let other = Rc::new(RefCell::new(joined(&machine)));
        let by = Rc::clone(&other);
        let taken = Rc::new(std::cell::Cell::new(false));
        let said = Rc::clone(&taken);
        let mut answered = None;
        let more = between::between(
            me,
            call,
            move || {
                if by.borrow_mut().system().lock(Lock::Writer, How::Exclusive, false).expect("it is asked") {
                    said.set(true);
                }
            },
            || answered = Some(hold.checkpoint_unless_writing()),
        );
        assert!(matches!(answered, Some(Ok(_))), "call {call}: {answered:?}");
        if taken.get() {
            other.borrow_mut().system().unlock(Lock::Writer).expect("it is let go");
            calls += 1;
        }
        if !more {
            break;
        }
    }
    assert!(calls > 4, "{calls}");
}

/// With more free extents than half the lease entries, the largest are punched, the lowest first of those as large:
/// as many as half the entries, less those leased already.
#[test]
fn the_largest_free_extents_are_punched_through_half_the_lease_entries_at_most() {
    use hardwood_kernel::lockfile::LEASES;
    let machine = Machine::new();
    let mut hold = made(&machine);
    // Rows of a page each, and every other one deleted: many free extents, of a page or a few.
    hold.transact(|db| (0..400u16).try_for_each(|key| db.put(b"t", &key.to_be_bytes(), &[1; 1800]).map(|_| ())))
        .expect("it is committed");
    hold.transact(|db| (0..400u16).step_by(2).try_for_each(|key| db.delete(b"t", &key.to_be_bytes()).map(|_| ())))
        .expect("it is committed");
    put(&mut hold, 1, 1, 600);
    put(&mut hold, 2, 1, 600);
    // A commit that begins the chain of what the space is said in again leaves the chain before waiting under it, and
    // what nothing was free for lies at the end: the next commit frees it.
    put(&mut hold, 3, 1, 600);
    let leased = hold.lease(1).expect("it is leased");
    let before = data(&machine);
    // The free extent that ends what was given out is cut off the file, and what the file had past it with it.
    let end = hold.tree().store().end();
    let end = hold.tree().store().end();
    let tail = hold.tree().space().free().last().filter(|(first, pages)| first + pages == end);
    let (cut_at, _) = tail.expect("free pages end what was given out");
    let cut = before.len() as u64 / PAGE - cut_at;
    let mut free: Vec<(u64, u64)> =
        as_long(&mut hold, &machine, 1).into_iter().filter(|(first, _)| *first < cut_at).collect();
    assert!(free.len() > LEASES, "{} free extents", free.len());
    free.sort_by_key(|&(first, pages)| (std::cmp::Reverse(pages), first));
    let punched = &free[..LEASES / 2 - 1];
    let given = hold.give_back(1).expect("it gives back");
    let after = data(&machine);
    assert_eq!(after.len() as u64, cut_at * PAGE, "cut at the free pages that end what was given out");
    assert_eq!(given, cut + punched.iter().map(|(_, pages)| pages).sum::<u64>());
    for extent in &free {
        let was = &before[(extent.0 * PAGE) as usize..((extent.0 + extent.1) * PAGE) as usize];
        assert_eq!(zeros(&after, *extent), punched.contains(extent) || was.iter().all(|byte| *byte == 0), "{extent:?}");
    }
    hold.end_lease(leased).expect("it ends");
}

/// A database whose last tree, dropped, leaves free pages that end what was given out, with rows kept before them.
fn with_free_pages_at_the_end(machine: &Machine) -> Hold<Process> {
    let mut hold = made(machine);
    for key in 0..20 {
        put(&mut hold, key, 1, 600);
    }
    large(&mut hold, b"a", 0xA1);
    drop_tree(&mut hold, b"a");
    put(&mut hold, 20, 1, 600);
    put(&mut hold, 21, 1, 600);
    // A commit that begins the chain of what the space is said in again leaves the chain before waiting under it, and
    // what nothing was free for lies at the end: the next commit frees it.
    put(&mut hold, 22, 1, 600);
    hold
}

/// The free pages that end what was given out are cut off the file where there are as many as are given back, and not
/// where there is one fewer.
#[test]
fn the_free_pages_that_end_the_file_are_cut_off_where_there_are_as_many_as_are_given_back() {
    let machine = Machine::new();
    let mut hold = with_free_pages_at_the_end(&machine);
    hold.catch_up().expect("it follows");
    let end = hold.tree().store().end();
    let tail = hold.tree().space().free().last().filter(|(first, pages)| first + pages == end);
    let (first, pages) = tail.expect("free pages end what was given out");
    assert!(pages > 1, "{pages}");
    let long = data(&machine).len() as u64;
    hold.give_back(pages + 1).expect("it gives back");
    assert_eq!(data(&machine).len() as u64, long, "one fewer than are given back");
    hold.give_back(pages).expect("it gives back");
    assert_eq!(data(&machine).len() as u64, first * PAGE);
}

/// A holder that knew the file longer than another cut it writes past where it was cut, and grows it again: what it
/// writes reads back, to the one that cut it too.
#[test]
fn a_holder_that_knew_the_file_longer_grows_it_again_where_it_was_cut() {
    let machine = Machine::new();
    let mut hold = with_free_pages_at_the_end(&machine);
    let mut other = joined(&machine);
    let long = data(&machine).len();
    assert!(hold.give_back(GIVES_BACK).expect("it gives back") >= LARGE);
    let short = data(&machine).len();
    assert!(short < long, "{long} to {short}");
    large(&mut other, b"b", 0xB1);
    large(&mut other, b"c", 0xC1);
    assert!(data(&machine).len() > short);
    assert!(whole(&mut hold, b"b", 0xB1) && whole(&mut hold, b"c", 0xC1));
}
